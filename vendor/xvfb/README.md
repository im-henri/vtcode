# Embedded Xvfb

VTCode ships a static, position-independent x86-64 Linux Xvfb built from
[X.Org server 21.1.26](https://lists.x.org/archives/xorg-announce/2026-November/003760.html),
libfontenc 1.1.10, libXfont2 2.0.10 and the other
[pinned sources](build/sources.lock). Cargo embeds the compressed executable.
VTCode verifies its [SHA-256](../../src/gui/display.rs) before loading it into
a sealed memory file. Neither a normal Cargo build nor a remote session
needs to download Xvfb or run the build recipe.

The [recipe](build/compile.sh) uses the keyboard compiler integration sources
and XKB patch from [unpins/xvfb v21.1.24-1](https://github.com/unpins/xvfb/tree/v21.1.24-1).
That tag only identifies the helper code. Xvfb and xkbcomp are compiled
from their own X.Org releases. The server compiles keymaps in a forked
child using anonymous file descriptors. [assets.py](build/assets.py) and
[assets.c](build/assets.c) embed the layout files and core bitmap fonts in
the executable. See [third-party notices](../../THIRD_PARTY_NOTICES.md#embedded-x-server-notices).

## Rebuild on x86-64 Linux

Install Bash, curl, sha256sum and Podman. From the repository root, run

```sh
bash vendor/xvfb/build.sh
cache="${XDG_CACHE_HOME:-$HOME/.cache}/vtcode-xvfb-src"
file=xvfb-21.1.26-x86_64-linux.zst
cmp "$cache/out/$file" "vendor/xvfb/$file"
```

The script caches source archives and checks every SHA-256 before extraction.
Only fetching sources and preparing the [Alpine toolchain](build/Dockerfile)
need network access. Compilation runs in a fresh container with networking
disabled. The recipe checks for a position-independent executable with no
dynamic dependencies and starts Xvfb on a private display before compression.

The base image is pinned by digest. Alpine package revisions can change
when rebuilding the toolchain. This bundle used GCC 15.2.0, musl 1.2.6,
pixman 0.46.4, libmd 1.3.0, zlib 1.4 and zstd 1.6.0. Investigate any
unexpected digest change before replacing the checked-in file.

## Update

1. Review [X.Org advisories](https://www.x.org/Development/Security/) and
   check source hashes against the upstream release announcements. Update
   the lock file, recipe versions, toolchain and notices as needed.
2. Build twice from clean containers and compare the results. Copy the
   reviewed archive from the cache into this directory. Update its filename
   and compressed SHA-256 in `src/gui/display.rs` and remove the old archive.
3. Update the minimum release in `tests/remote_gui.rs`. Run the
   [Linux display and native SSH tests](../../docs/remote-gui-testing.md)
   with the new bundle. Existing sessions keep their running X server
   until they end and the remote service restarts.
