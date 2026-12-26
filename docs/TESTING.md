# Testing

| Suite | Where | Runs on | What it covers |
|---|---|---|---|
| Unit tests | `#[cfg(test)]` modules in both crates | Linux and Windows | The platform-free decisions: listings, identities, local changes, remote changes, pin rules, fetch ranges, restore, command parsing |
| Sync root tests | `crates/pdfs-cfapi/tests/windows.rs` | Windows | A real sync root on NTFS served from the fake Drive: listing, hydrating, cancelling, deletes, renames, edits, new items, Drive's changes, pins, a restart |
| Conformance | `crates/pdfs-cfapi/tests/conformance.rs` | Windows | The shared filesystem conformance scenarios of `pdfs-vfs`, run through a sync root, with the errors Windows gives where Win32 has no POSIX code |
| Kill runs | `crates/pdfs-cfapi/tests/kill.rs` | Windows | A host that is killed at any moment, again and again, while files in its sync root change. The next one must bring the folder and Drive to the same state, with every file as the user left it |
| Host tests | `crates/pdfs-host/src/*.rs` | Windows | The single-instance lock, the stop signal, the control pipe end to end |
| Installer | the `msi` CI job | Windows | Build, install, check, uninstall |

All of them run against `FakeDrive`, the simulated Drive from `pdfs-drive` (feature `sim`). No
test needs an account or the network.

## Running them

```powershell
cargo test --workspace --all-features -- --nocapture
```

`--all-features` turns on `pdfs-cfapi`'s `test-support` feature, which the sync root tests need.
On Linux the same command runs the unit tests; the Windows tests are left out by `cfg(windows)`.

The sync root tests register real sync roots under `%TEMP%`, one at a time. A test that panics
still unregisters its root on the way out. If a run is killed, a stale registration of a
folder under `%TEMP%` can stay behind; it does no harm, and each run uses new folders.

## Kill runs

The host runs in a process of its own and is killed after a random time, or at the moment Drive has
made its nth change. The fake Drive keeps a journal on disk, so it outlives the host. After a few
kills the last host has a minute to bring both sides together.

Each run follows a seed. A failure prints it, with what was done to the folder and the host's log:

```powershell
$env:PDFS_SIM_SEED = "20"      # one run, or a range: "1-40"
cargo test -p pdfs-cfapi --all-features --test kill -- --nocapture
```

A kill may bring back what was deleted or moved just before it: Windows had not told the host yet.
It must never lose or change a file that was not deleted.

A program whose change Windows was asking the host about as it died can wait without an end, for a delete or a
rename, and the next host does not free it. The run starts that host while the program still waits, and cancels the
change ten seconds after the kill, as a user would. The dead host may have noted the change already. The next one takes a
rename back that did not reach the disk, and makes a delete. A change that is refused or cancelled is made again.

## Writing a sync root test

Windows sends the process that connected a root no callbacks for its own I/O. A test acts the
way a user would, from another process: `list` runs `cmd /c dir` to populate a folder, `fetch`
runs `cmd /c copy` to hydrate a file, `attrib +P` pins. The test process then checks the result
on disk and on the fake Drive (`drive.tree()`, `drive.lookup()`), waiting with `eventually` for
what happens in the background.

## CI

| Job | Runner | Runs |
|---|---|---|
| `linux` | `ubuntu-24.04` | `cargo fmt --check`, clippy with `-D warnings`, the unit tests |
| `windows` | `windows-2025` and `windows-11-arm` | clippy with `-D warnings`, every test, and `pdfs-host` with no session stored |
| `msi` | `windows-2025` and `windows-11-arm` | Builds the installer, installs, checks and uninstalls it, and keeps it as the `pdfs-host-msi-x64` and `pdfs-host-msi-arm64` artifacts |

The shared crates have their own Windows job in proton-drive-linux (`windows-core`), which tests
`pdfs-vfs` on `windows-2025`.

## By hand

What CI cannot do is tested on a real machine with a test account
([step 8f](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md#steps)): sign-in,
Explorer's own menus and icons, Office and other programs saving files, sleep and resume, losing
and regaining the network, and an uninstall of a folder in use. Use an account that holds no data
you cannot lose.
