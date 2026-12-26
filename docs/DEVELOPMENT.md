# Development guide

- [Setup](#setup)
- [Building and running](#building-and-running)
- [Checking from Linux](#checking-from-linux)
- [Working on the shared crates](#working-on-the-shared-crates)
- [Debugging the host](#debugging-the-host)
- [Building the installer](#building-the-installer)
- [Common changes](#common-changes)

The [architecture](ARCHITECTURE.md) explains how the pieces fit together, and
[testing](TESTING.md) what runs where.

## Setup

On Windows: Rust 1.99 or newer with the `x86_64-pc-windows-msvc` toolchain, and the Visual
Studio Build Tools with the C++ workload. The integration tests need an NTFS volume and Windows
10 1809 or newer.

```powershell
git clone https://github.com/narrrl/proton-drive-windows.git
cd proton-drive-windows
cargo build --workspace
```

The shared crates come from proton-drive-linux as git dependencies, pinned to one commit by `rev` in
`Cargo.toml`. `Cargo.lock` is checked in, and CI builds with `--locked`, so every build uses the
same code. To move to a newer Linux client, set the new commit in all four `rev`s, keep
`proton-drive-rs` at the version that commit uses, and commit the updated lockfile:

```powershell
cargo update -p pdfs-core -p pdfs-drive -p pdfs-store -p pdfs-vfs
```

## Building and running

```powershell
cargo run -p pdfs-host -- login
cargo run -p pdfs-host                    # serves %USERPROFILE%\Proton Drive until Ctrl+C
cargo run -p pdfs-host -- status          # in a second console
```

To keep a development host apart from an installed one, give it its own instance and folder:

```powershell
$env:PDFS_INSTANCE = "dev"
cargo run -p pdfs-host -- login
cargo run -p pdfs-host -- run --root "$env:USERPROFILE\Proton Drive (dev)"
```

Stop an installed host first (`pdfs-host stop`) if you use the default instance: only one host
runs per user and instance.

Remember that the host's own process gets no callbacks for its own I/O. Look at the folder in
Explorer or from another console, not from code inside the host.

## Checking from Linux

Everything that holds decisions builds and is tested on Linux, and the Windows code can be
checked with the GNU target:

```bash
rustup target add x86_64-pc-windows-gnu
export AWS_LC_SYS_USE_SYSTEM=0
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy --workspace --all-targets --all-features --target x86_64-pc-windows-gnu -- -D warnings
```

The cross clippy needs `x86_64-w64-mingw32-gcc` (the `mingw-w64` package). It catches type and
lint errors; the Windows integration tests run only on Windows. Wine is not a substitute: it
passes Unix paths through to the host and has no Cloud Files driver.

## Working on the shared crates

A change to `pdfs-core`, `pdfs-store`, `pdfs-drive` or `pdfs-vfs` lands in proton-drive-linux.
To build this repository against a local checkout of it before it lands, without changing
`Cargo.toml`, use a patch file:

```toml
# ../patch.toml
[patch."https://github.com/narrrl/proton-drive-linux"]
pdfs-core = { path = "../proton-drive-linux/crates/pdfs-core" }
pdfs-vfs = { path = "../proton-drive-linux/crates/pdfs-vfs" }
```

```bash
cargo test --config ../patch.toml --workspace --all-features
```

Patch every shared crate the change touches, and the ones that depend on them. Land the shared
change first (its CI includes the `windows-core` job), then open the pull request here and move the
four `rev`s to a commit that has it.

## Debugging the host

- `PDFS_LOG=debug` logs every callback, settled path, change and upload. Narrow it with
  `PDFS_LOG=info,pdfs_cfapi=debug`.
- The log is in the console and in `host.log` (see
  [Configuration](CONFIGURATION.md#file-locations)).
- `pdfs-host status` shows the link and the queue. The store is SQLite: open a copy of
  `cache.db` with `sqlite3` to look at `nodes` and `pending_op`.
- To start from scratch: `pdfs-host unregister`, then delete the state folder for your instance.
  This throws away queued changes.

## Building the installer

```powershell
dotnet tool install --global wix --version 6.0.2
.\packaging\build-msi.ps1
msiexec /i target\pdfs-host-x64.msi /l*v install.log
```

`packaging/wix/pdfs-host.wxs` holds the package. Keep the `UpgradeCode` as it is: it ties every
version together, so a new MSI replaces the old one. A component that holds a file has a fixed
`Guid`; keep it when you change the component, and give a new component a new one.

## Common changes

- **A new `pdfs-host` command:** the arguments in `crates/pdfs-host/src/args.rs`
  (with a parsing test), the command in `cli.rs` or its own module, and an entry in
  [`docs/CLI.md`](CLI.md).
- **A new control request served on Windows:** `crates/pdfs-host/src/services.rs` when it
  needs nothing of Windows, with a test there; otherwise `control::answer` in `control.rs`, and the
  pipe test there. The protocol itself lives in proton-drive-linux's `pdfs-core`.
- **A new callback or Cloud Files call:** the decision goes into a module that builds everywhere,
  with tests on Linux; the Win32 call into `syncroot`, `watch`, `follow` or `pinning`, with a test
  in `crates/pdfs-cfapi/tests/windows.rs`.
- **A user-visible change:** the matching page under `docs/`, and the `[Unreleased]` section of
  [`docs/CHANGELOG.md`](CHANGELOG.md).

## Releasing

1. In a pull request, set `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock` follows, and
   rename `[Unreleased]` in `docs/CHANGELOG.md` to `[<version>] - <date>`, with a new empty
   `[Unreleased]` above it. `packaging/release-notes.sh <version>` prints what the release page will
   say.
2. Start the **Release** workflow by hand on the branch. It does everything except publish.
3. After the merge, tag the commit on `main` as `v<version>` and push the tag. The workflow checks that
   the tag, `Cargo.toml` and the changelog agree, runs the whole CI, and publishes the installer and the
   portable zip with `SHA256SUMS`, an SBOM and a build attestation. Then it downloads the release and
   verifies every file. These steps are shared by the apps and live in
   [proton-rs](https://github.com/narrrl/proton-rs/tree/main/.github/actions).

To check a file of a release, run `gh attestation verify <file> --repo narrrl/proton-drive-windows`.

The files are not signed: that needs a code-signing certificate.
