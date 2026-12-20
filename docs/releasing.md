# Releasing

VTCode only installs updates that are signed with a release key. This guide
covers the keys and the extra release steps. See [Updates](updates.md) for how
updates work for users.

## Create the keys (once)

Create a main key and a backup key:

```sh
cargo run --example update_key -- generate PATH/vtcode-main.key
cargo run --example update_key -- generate PATH/vtcode-backup.key
```

Each command prints a public key. Add both to `assets/update-keys.txt` and
commit that file. A build without keys cannot install updates, so do this
before you build the first release that can update itself.

The private key files are not encrypted:

- Store them on encrypted offline storage, in two different places.
- Never commit them, upload them or give them to CI.
- Anyone with one of them can publish updates that VTCode installs. If you
  lose both, users have to update by hand.

## Publish a release

1. Bump the version, then build the Windows x86_64 ZIP and the Linux x86_64
   tarball from the same clean commit. Use `python scripts/local.py release`
   on Windows and `python scripts/local.py linux-release` on Linux or WSL.
   Put both archives, `vtcomplete_inline_model.bin` and their checksum files
   in one folder. Both builds produce the same model asset.

   On Windows, `linux-release` copies the committed sources to WSL's own disk
   first, because Git and file reads through the WSL mount of a Windows
   folder are very slow. The copy carries the revision and fingerprint that
   Windows checked, and the build fails if its files differ.

   Releases skip clippy, which changes nothing that ships; `local.py test` and
   CI still run it. Releases use 6 build jobs and 6 test threads. Set `CARGO_BUILD_JOBS` and
   `RUST_TEST_THREADS` to change that. Timing-sensitive tests can fail under
   this load, so failed tests are rerun together with the same settings.
   Tests that fail again run one at a time on a single thread. The release
   continues if they pass, and the test report lists them under `rerun` and
   `passedAlone`; mention them in the release notes. A test that still fails,
   or too many failures to be load, stop the release.
2. Sign the update information, with the same commit still checked out:

   ```sh
   python scripts/local.py sign-update dist/v1.2.3 --notes notes.md --key PATH/vtcode-main.key
   ```

   This checks the archives and the model, writes `vtcode-update.json` and makes sure that
   builds with the keys in `assets/update-keys.txt` accept it.
   To skip the tests, build with `--release-without-tests`, then add
   `--allow-untested` to `verify` and `sign-update`. The packages record that
   the tests were skipped; say so in the release notes too.
3. Create a **draft** release with the tag `v1.2.3`. Upload the archives, the
   model, their checksums and `vtcode-update.json`. Check the draft, then publish
   it as the latest release. Keep published release files immutable and publish
   newer weights with a new release.

VTCode finds updates through GitHub's latest release. A latest release without
`vtcode-update.json` stops updates until the next one that has it.

Turn on immutable releases in the GitHub repository settings to prevent
changes to published files.

The first release with the updater must be installed by hand, because older
versions cannot update themselves. Before relying on updates, publish a small
follow-up release and update a real Windows and a real Linux install to it.

## Pull a bad release

Mark the previous release as the latest one on GitHub. It must have its own
`vtcode-update.json`. After their next check, users who have not installed the
bad release are no longer offered it, and a downloaded copy is dropped.
Installed copies are not downgraded, so publish a fix with a higher version
number as soon as you can. Users can also run `vtcode --rollback` before the updated version confirms startup.

Clients that saw the bad version ignore older ones, so the fix must have a
higher version number.

## Replace a key

Either key can sign, and a release can have signatures from several keys
(repeat `--key`).

1. Put the new public key in `assets/update-keys.txt`. If a key was lost,
   remove it. If a key was **stolen**, also tell users to update right away:
   their installs trust it until they do.
2. Sign that release with a key that installed versions already trust.
3. Once users have updated, sign with the new key.

## Keep versions compatible

Old and new windows can run together, and users can roll back:

- **Saved files:** the previous release must be able to read settings, sessions
  and other saved data. Add optional fields instead of changing old ones. Read
  a new format for at least one release before writing it.
- **Remote protocol:** raise `remote::VERSION` for any change to the wire
  format or its meaning. A test detects changes to the wire types in
  `src/remote*.rs`. After raising the version, update the `VTCR` prefix in
  `src/remote_wire.rs` and both markers in `src/frame_profile_tests.rs`.
  Put the value the test prints in `src/remote_protocol.lock`.
  It can't detect changed behavior or types in
  other files. Test a new client with the previous server, and the reverse,
  whenever the version stays the same.
- **Restart and self-test:** older versions start newer ones with
  `--update-self-test` and `--restarted FILE`. Keep both, the self-test output,
  the restart exit code and the restart file's fields compatible.

## Test updates

```sh
uv pip install pywinpty pyte    # On Linux, only pyte
python scripts/drive_updates.py
```

This builds four versions with the `update-test` feature and a throwaway key,
then runs real updates in a terminal against a local server. Run it on Windows
and Linux before releases that change updates, startup, exit or terminal
input. `local.py` refuses to package a build with that feature.

The script compiles on the test host. When changing how the executable is
replaced, also test the packaged Linux build on a glibc 2.28 host and check
exFAT, SMB and NFS installs by hand.
