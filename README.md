<div align="center">

# Proton Drive for Windows

**Proton Drive in Windows Explorer.** My files as a folder whose files download when you open
them, can be kept on the device or freed again, and upload when you change them. Unofficial,
written in Rust, and built on the Windows Cloud Files API, the API OneDrive uses.

[![CI](https://github.com/narrrl/proton-drive-windows/actions/workflows/ci.yml/badge.svg)](https://github.com/narrrl/proton-drive-windows/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 1.99+](https://img.shields.io/badge/rust-1.99%2B-orange.svg)](https://www.rust-lang.org)
[![Buy me a coffee](https://img.shields.io/badge/Buy%20me%20a%20coffee-FFDD00?logo=buymeacoffee&logoColor=black)](https://buymeacoffee.com/narl)

</div>

> [!IMPORTANT]
> This is an **unofficial**, community-built client. It is not affiliated with, endorsed by, or
> supported by Proton AG. "Proton" and "Proton Drive" are trademarks of Proton AG, used here only
> to describe what the software talks to.

> [!WARNING]
> **Preview.** Every part is tested on a Windows CI runner against a simulated Drive. Acceptance
> on a real machine with a real account
> ([step 8f](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md#steps)) is
> under way. There is no release yet. Try it only with data you have another copy of.

## Features

- **Your Drive as a folder.** `%USERPROFILE%\Proton Drive` lists My files. Files are
  placeholders until they are opened. Then they download a block at a time, so a large file can
  be read without fetching all of it first. Explorer shows each file's state with the usual
  cloud icons.
- **Always keep on this device, or free up space.** Explorer's own menu items keep a file or a
  whole folder downloaded, or drop the downloaded bytes again. `pdfs-host pin` and
  `pdfs-host unpin` do the same from a terminal.
- **Changes go both ways.** New files and folders, edits, renames, moves and deletes in the
  folder are queued on disk and uploaded. They survive a lost connection, a crash or a reboot.
  What changes on Drive from other devices shows in the folder within seconds.
- **Works offline.** Files you have opened or pinned stay readable. Changes wait in the queue
  until Drive can be reached again.
- **Names Windows cannot hold** (`a?.txt`, `CON.txt`, a trailing dot, two names that differ
  only in case) are shown with a reversible escape, the one rclone uses.
- **An icon in the notification area** shows whether everything is uploaded, and pauses the sync,
  shows changes that keep failing, signs in and out, and opens the folder, the settings or the log.
- **Tells you about new versions,** if you turn that on in the settings.
- **Trash, earlier versions, sharing and search** from a terminal: restore what was deleted or
  overwritten, share by email or public link, and get files others share with you.
- **Sign-in** in a window or a terminal, with two-factor authentication, a mailbox password and CAPTCHA. The session is
  kept in Windows Credential Manager.
- **No administrator rights.** A per-user installer, and a background process that starts when
  you sign in to Windows.

The Linux client's desktop app, Photos and synced folders are not part of the Windows client yet.

## Install

There is no release yet. The installer from the latest CI run on `main` works for trying it:

1. Open the [latest CI run on `main`](https://github.com/narrrl/proton-drive-windows/actions/workflows/ci.yml?query=branch%3Amain),
   and download the `pdfs-host-msi-x64` artifact, or `pdfs-host-msi-arm64` for a PC with an ARM
   processor (you need to be signed in to GitHub).
2. Unzip it and run the installer in it. It is not signed yet, so SmartScreen warns first: choose
   **More info → Run anyway**.
3. Sign in, in the window that opens.

Your files appear in `%USERPROFILE%\Proton Drive`, and the folder comes back at every sign-in
to Windows. [Installation](docs/INSTALL.md) also covers building from source, updating and
uninstalling. [Getting started](docs/GETTING_STARTED.md) walks through the first steps.

## Quick start from a terminal

```powershell
pdfs-host login               # sign in; starts the host when it is installed
pdfs-host status              # account, folder, link, cache and queue
cd "$env:USERPROFILE\Proton Drive"
pdfs-host pin Documents       # keep a folder on this device
pdfs-host unpin big.iso       # free a file's space again
pdfs-host pause               # hold changes back until `pdfs-host resume`
pdfs-host stop                # stop serving the folder
```

The installer puts `pdfs-host.exe` in `%LOCALAPPDATA%\Programs\Proton Drive (pdfs)`. All
commands are in the [command-line reference](docs/CLI.md).

## Documentation

The documentation is in [`docs/`](docs/README.md).

| | |
|---|---|
| [Getting started](docs/GETTING_STARTED.md) | From installing to your first pinned folder |
| [Installation](docs/INSTALL.md) | The installer, building from source, updating, uninstalling |
| [FAQ](docs/FAQ.md) | Short answers to common questions |
| [Command-line reference](docs/CLI.md) | Every `pdfs-host` command |
| [Configuration](docs/CONFIGURATION.md) | `config.json`, file locations, environment variables, start at sign-in |
| [Troubleshooting](docs/TROUBLESHOOTING.md) | The log, and fixing common problems |
| [Security model](docs/SECURITY_MODEL.md) | What protects your files, what stays on this computer, what can reach the host |
| [Changelog](docs/CHANGELOG.md) | What changed |

For contributors: [development guide](docs/DEVELOPMENT.md), [architecture](docs/ARCHITECTURE.md)
and [testing](docs/TESTING.md). The plan and its findings are in the Linux repository's
[`docs/WINDOWS.md`](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md).

## How it works

`pdfs-host` runs per user, in the background. It holds your session, registers the folder as a
Cloud Files sync root, and answers Windows when Explorer or a program lists a folder or reads a
file that is not downloaded yet. Changes in the folder are queued in a local database and
uploaded. A follower reads Drive's change feed and updates the placeholders. Everything is
end-to-end encrypted with your Proton keys before it leaves the machine, through a Rust
implementation of Proton's Drive SDK.

Listings, reads, the upload queue, the local store and the Drive client are shared with
[Proton Drive for Linux](https://github.com/narrrl/proton-drive-linux) (`pdfs-core`,
`pdfs-store`, `pdfs-drive`, `pdfs-vfs`). They are built and tested on Windows there too. This
repository holds only what Windows needs:

| Crate | What it does |
|---|---|
| `pdfs-cfapi` | The Cloud Files adapter: registers the sync root, answers the callbacks, watches the folder for edits, applies Drive's changes and pin states |
| `pdfs-host` | The per-user process: the notification area icon, sign-in, the control pipe, the commands |

The [architecture](docs/ARCHITECTURE.md) has the details.

## Names

| What | Name |
|---|---|
| This repository | `proton-drive-windows` |
| Installer for Proton accounts | `proton-drive-windows` |
| Installer for [Axion](https://github.com/narrrl/axion), the self-hosted server | `axion-drive-windows` (planned) |

## Contributing

Bug reports and patches are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the workflow
and the checks CI runs, and [SECURITY.md](SECURITY.md) to report a vulnerability privately.

## Support

Proton Drive for Windows is free and built in spare time. If it saves you a few headaches, you
can [buy me a coffee](https://buymeacoffee.com/narl).

<a href="https://buymeacoffee.com/narl"><img src="https://img.shields.io/badge/Buy%20me%20a%20coffee-FFDD00?logo=buymeacoffee&logoColor=black" alt="Buy me a coffee"></a>

## License

Released under the [MIT License](LICENSE).

Proton Drive is a service of Proton AG. This project is an independent client and carries no
affiliation with or endorsement from Proton AG.
