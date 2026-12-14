# Toolchain only. Source compilation runs with networking disabled.
FROM docker.io/library/alpine@sha256:9a02d613f3a6d99870f9a9dd74a8cd2fe7cd1e61ff8d0b44381464e26b8b8d0d
RUN apk add --no-cache \
    build-base bash bison flex python3 py3-packaging \
    linux-headers meson ninja pkgconf xorgproto xtrans \
    libx11-dev libxdmcp-dev \
    libmd-dev pixman-dev pixman-static zlib-dev zlib-static bdftopcf \
    mkfontscale zstd gettext-dev libxml2-utils util-macros libxslt \
    perl font-util-dev gzip tar xz
WORKDIR /work
