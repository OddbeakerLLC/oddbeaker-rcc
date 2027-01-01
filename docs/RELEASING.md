# Releasing RCC

Two ways to produce release binaries. Both produce the same artifacts: one
`rcc-<target>.zip` per target containing `rcc-agent` (+ `rcc-agent.exe` on
Windows) and `rcc-app` (+ `rcc-app.exe` on Windows). The Windows
release job additionally builds the per-user Inno Setup installer
(`RCC-<version>-x64-setup.exe`, from `packaging/windows/rcc.iss`); the Linux
release job additionally builds the `.deb` (`scripts/build-deb.sh`) and the
AppImage (`scripts/build-appimage.sh`).

## GitHub Actions (default distribution path)

The `release` workflow (`.github/workflows/release.yml`) triggers on a `v*`
tag push:

1. Builds release binaries on `windows-latest` (`x86_64-pc-windows-msvc`) and
   inside an `ubuntu:20.04` container (`x86_64-unknown-linux-gnu`).
2. Uploads each zip as a workflow artifact.
3. On a tag (not on manual dispatch): attaches the zips to a GitHub Release
   for the tag and force-mirrors the unzipped binaries to the artifacts-only
   `dist` branch (layout `dist/<target>/rcc-agent[.exe]`), fetchable over
   plain git.

**Linux minimum glibc: 2.31.** The Linux leg deliberately builds inside an
`ubuntu:20.04` container so the shipped binaries (zip, `.deb`, AppImage) run
on older distros — the container base IS the minimum glibc. Building on
`ubuntu-latest` instead linked v0.1.7 against glibc 2.43 and the `.deb`
failed at launch on older boxes (`version 'GLIBC_2.43' not found`), even
though the deb declares `libc6 (>= 2.31)`. If the floor ever needs to move,
change the container image in `release.yml` AND the `Depends:` line in
`scripts/build-deb.sh` together.

**Dry run without publishing:** run the workflow manually
(`workflow_dispatch`) — it does steps 1–2 only. Use this to verify the build
legs before cutting a tag.

**Before tagging:** bump `version` in the root `Cargo.toml`
(`[workspace.package]`) so the binaries self-identify (v0.1.1 was tagged
without a bump and the agent console reported 0.1.0).

History: v0.1.0 failed because `aws-lc-sys` (pulled in by rustls default
features) needs NASM/CMake on Windows MSVC — removed, ring provider only.
v0.1.1 still failed because the Linux packaging step wrote its zip into
`target/` instead of the repo root, so `upload-artifact` found no files and
the `release` job never ran (fixed 2026-12-30, along with a missing
`actions/checkout` in the `release` job that would have broken the `dist`
mirror).

## Local build (no GitHub dependency)

```sh
scripts/build-release.sh            # host target
scripts/build-release.sh x86_64-pc-windows-msvc   # on a Windows box
```

Run it on each OS you ship binaries for; cross-compiling the Windows MSVC
target from Linux is not supported (ring's build script cannot
cross-compile). The resulting `rcc-<target>.zip` files are identical in
content to the CI artifacts — distribute them directly, or attach them to a
GitHub Release via the web UI (Releases → Draft a new release → pick the
tag → drop the zips) if public downloads are wanted without CI.
