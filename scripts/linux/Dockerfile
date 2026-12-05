FROM quay.io/pypa/manylinux_2_28_x86_64@sha256:4131ddd7acb9c6c966af02fe7e71edc51e078c2d41f475966697676430bfa2ae
ARG GLIBC_BASELINE
ARG RUST_TOOLCHAIN

RUN test "$(getconf GNU_LIBC_VERSION)" = "glibc ${GLIBC_BASELINE}"

ENV RUSTUP_HOME=/opt/rustup
ENV CARGO_HOME=/opt/cargo
ENV PATH=/opt/cargo/bin:/opt/python/cp313-cp313/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 --retry 3 -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh && \
    sh /tmp/rustup-init.sh -y --no-modify-path --profile minimal \
      --default-toolchain "${RUST_TOOLCHAIN}" \
      --component clippy,rustfmt,rust-analyzer,rust-src && \
    chmod -R a+rX /opt/rustup /opt/cargo

# Bundle native dependencies while retaining dynamic glibc and its system loader.
ENV LIBGIT2_NO_PKG_CONFIG=1
ENV LIBZ_SYS_STATIC=1
ENV PCRE2_SYS_STATIC=1
ENV PYTHONUTF8=1
ENV PYTHONIOENCODING=utf-8
COPY run.sh /opt/vtcode-release.sh
ENTRYPOINT ["bash", "/opt/vtcode-release.sh"]
