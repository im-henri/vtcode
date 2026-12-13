# Embedded Xvfb

The Linux x86-64 build includes the unmodified [v21.1.24-1 release asset](https://github.com/unpins/xvfb/releases/download/v21.1.24-1/xvfb-21.1.24-1-x86_64-linux.zst).
Its SHA-256 is `3d37b304e32231532702f8173dd44287b31e5b03c474c9387820cf9e1e2a7003`.
The [upstream build](https://github.com/unpins/xvfb/tree/v21.1.24-1) links the server
statically and embeds the keyboard compiler, layouts and bitmap fonts.
See [third-party notices](../../THIRD_PARTY_NOTICES.md#embedded-x-server-notices).

Check upstream X.Org security fixes and unpins releases when preparing Linux
updates. Verify each new asset against the upstream release digest, review
the build inputs and notices, and update the file and digest in
`src/gui/display.rs` together. Run the Linux display and SSH tests on the
packaged build. Updates travel with VTCode. Restart the remote service and
end old GUI sessions to replace a running X server.
