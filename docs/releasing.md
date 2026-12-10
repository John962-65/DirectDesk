# Building and verifying a DirectDesk release

The checked-in gitlinks, patch files, Cargo lockfile, EasyTier digests and workflow tool versions are the inputs. A recursive HTTPS checkout of the public repositories needs standard GitHub Actions checkout permissions and no additional PAT.

```sh
git clone --recurse-submodules https://github.com/John962-65/DirectDesk.git
cd DirectDesk
git checkout <release-tag-or-commit>
git submodule update --init --recursive
python3 scripts/prepare_backend.py
```

The integrated sources are in `build/rustdesk` and `build/directlink`. Generate FRB and build the native bundle with the tool versions, dependency setup and commands from `.github/workflows/ci.yml`. Set `DIRECTDESK_RELEASE_TAG` when building a tagged distribution to embed its display version. The Xcode and MSVC jobs run on their native architecture. Ordinary main pushes compile the anonymously cloned public core and run the history scanner. The release workflow reuses the desktop jobs and takes packaging inputs from the same checkout.

## Linux from the integrated release bundle

Ubuntu 22.04 x64 needs `dpkg-deb`, `mksquashfs`, `tar`, `curl` and Python 3.10+. The script downloads the pinned Type 2 runtime and verifies its digest. With the Flutter bundle built by `scripts/build_backend.py`, run:

```sh
export CARGO_TARGET_DIR="$PWD/build/headless-target"
cargo build --manifest-path upstream/directlink/Cargo.toml --locked --release -p directlinkd
python3 scripts/package_linux.py v0.1.0-rc.1 --daemon "$CARGO_TARGET_DIR/release/directlinkd"
python3 scripts/release_files.py summarize v0.1.0-rc.1 --linux-only
(cd build/dist && sha256sum --strict -c SHA256SUMS.txt)
```

The packager extracts the DEB, uses the AppImage's own runtime to extract its SquashFS, and unpacks the headless archive. It verifies both executables against the Linux pins and compares each packaged license to its source. The systemd files are checked without installing a host service. Use an empty output directory for each version. The Linux-only manifest covers the local artifacts. The release manifest additionally requires the two Windows and two macOS files.

## Candidate and tag

1. Confirm `main` is clean, both repositories are accessible with public read access, and the intended commit passed the full-history Gitleaks scan. Verify that the gitlink dereferences to `be56eb8113f421365843c9314fe7324ab55dc128`.
2. For a build-only rehearsal run `gh workflow run release.yml --ref main -f version=v0.1.0-rc.1`. It uploads the verified `release-assets` workflow artifact. Manual dispatch creates neither a tag nor a Release.
3. To publish the tested commit, run the commands below, substituting the full commit ID. GitHub marks `-alpha`, `-beta` and `-rc` releases as pre-releases. Windows encodes the channel and sequence in the third numeric MSI version field for upgrades from alpha through final. The asset filename retains the distribution version.
4. Open **Actions → DirectDesk release** for the tag. Confirm that the Linux job verified the three archives, the Windows job extracted the offline EXE, verified its MSI and audited both PE tables, and macOS mounted and verified both DMGs. The publish job re-downloads all assets from a draft and checks their bytes before making the release visible.

```sh
git fetch origin main --tags
git tag -a v0.1.0-rc.1 <tested-commit> -m "DirectDesk v0.1.0-rc.1"
git push origin refs/tags/v0.1.0-rc.1
```

The release has seven binary packages, a license ZIP and `SHA256SUMS.txt`. From an empty directory run `gh release download v0.1.0-rc.1 -R John962-65/DirectDesk` followed by `sha256sum --strict -c SHA256SUMS.txt`. The Windows package is unsigned. The macOS bundle uses an ad-hoc signature. Native installation, platform permissions and real cross-machine sessions are the RC acceptance tests.
