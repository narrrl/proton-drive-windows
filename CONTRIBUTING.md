# Contributing

Thanks for taking the time. This is an unofficial Proton Drive client that people trust with real
files, so the bar for changes that touch the sync root, the queue or the store is deliberately
high; everything else is ordinary Rust review.

## Before you start

- Read the [development guide](docs/DEVELOPMENT.md) for building, running and debugging from
  source, and the [architecture](docs/ARCHITECTURE.md) for how Cloud Files maps onto the shared
  services. [`docs/README.md`](docs/README.md) indexes the rest.
- Most of the client is shared with [proton-drive-linux](https://github.com/narrrl/proton-drive-linux).
  A change to listing, reading, the queue, the store, sign-in or the control protocol belongs
  there, under its own rules (its `CONTRIBUTING.md`). Its
  [`docs/BUGS.md`](https://github.com/narrrl/proton-drive-linux/blob/main/docs/BUGS.md) is the
  bug ledger for the shared code, and
  [`docs/WINDOWS.md`](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md)
  the plan for this client.
- For anything larger than a fix, open an issue first so the design can be discussed before you
  spend the time.

## Development setup

```powershell
git clone https://github.com/narrrl/proton-drive-windows.git
cd proton-drive-windows
cargo build --workspace
```

Rust 1.99 or newer, with the MSVC toolchain on Windows. The platform-free parts build and test on
Linux too, and the Windows code can be checked there with the GNU target; see
[Checking from Linux](docs/DEVELOPMENT.md#checking-from-linux).

## Quality gates

CI runs these, and they must pass with zero warnings:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

on Linux and on `windows-2025`, and the installer check (`msi` job) on `windows-2025`. See
[testing](docs/TESTING.md).

## Making changes

- **Decisions go where they can be tested everywhere.** What to do with a callback, a change or
  a pin state belongs in a module with no Windows types, with unit tests; the Win32 calls stay
  thin. A change to Win32 behaviour gets a test in `crates/pdfs-cfapi/tests/windows.rs` that acts
  from another process, as a user would.
- **Never lose a local change.** A file out of sync may hold the only copy of an edit: nothing
  dehydrates, replaces or removes it before its upload has landed.
- **Typed errors and `?` over panics** on runtime paths. A refusal goes back to Windows as an
  NTSTATUS, so Explorer can say why.
- **`unsafe` blocks carry a `// SAFETY:` comment** saying why the call is sound.
- **Messages stay in English.** The host has no translated interface yet.
- **Document what users see.** A new command, setting or behaviour belongs in the matching page
  under `docs/` and in the `[Unreleased]` section of [`docs/CHANGELOG.md`](docs/CHANGELOG.md).
- **The installer's `UpgradeCode` and component GUIDs stay fixed** (see the
  [development guide](docs/DEVELOPMENT.md#building-the-installer)).

## Commits and pull requests

Commits follow scoped [Conventional Commits](https://www.conventionalcommits.org), e.g.
`fix(cfapi,host): a restarted host knows the placeholders made before`.

A pull request should state:

- the user-visible effect and which crates it touches,
- the shared-crate pull request it depends on, if any,
- the commands you ran to verify it, and what the Windows CI job showed,
- and, explicitly, any data-loss, upgrade or installer implications.

## Security

Do not open a public issue for a vulnerability; see [SECURITY.md](SECURITY.md).
