# Installation

- [Requirements](#requirements)
- [The installer](#the-installer)
- [The portable zip](#the-portable-zip)
- [What the installer sets up](#what-the-installer-sets-up)
- [Updating](#updating)
- [Uninstalling](#uninstalling)
- [Build from source](#build-from-source)
- [Building the installer](#building-the-installer)

## Requirements

- Windows 10 version 1809 or newer, or Windows 11, on x64 or ARM64.
- An NTFS volume for the folder. Cloud Files does not work on FAT32, exFAT or network drives.
- A Proton account.

## The installer

There is no release yet. Every CI run on `main` builds the installer and keeps it as an artifact:

1. Open the
   [CI runs on `main`](https://github.com/narrrl/proton-drive-windows/actions/workflows/ci.yml?query=branch%3Amain)
   and pick the latest green one. GitHub only offers artifacts to signed-in users.
2. Under **Artifacts**, download `pdfs-host-msi-x64` and unzip it, or `pdfs-host-msi-arm64` for a PC with an ARM
   processor. **Settings → System → About** says which one it has.
3. Run the installer in it. It is not signed yet, so SmartScreen says "Windows protected your PC":
   choose **More info → Run anyway**.
4. Sign in, in the window that opens at the end
   ([Getting started](GETTING_STARTED.md#2-sign-in)).

For a silent install, which also does not start the host at the end:

```powershell
msiexec /i pdfs-host-x64.msi /qn PDFS_NO_START=1
```

## The portable zip

`pdfs-host-portable-x64.zip` and `pdfs-host-portable-arm64.zip` hold the same two programs, for running without installing. Unzip it to a
folder that stays, and start `pdfs-hostw.exe`. It sets up no start at sign-in, no Start menu entry and
no uninstaller. Before you delete it, run `pdfs-host unregister`.

## What the installer sets up

The installer is per user. It needs no administrator rights, and it changes nothing for other
users of the machine.

| What | Where |
|---|---|
| `pdfs-host.exe` (commands, with a console) and `pdfs-hostw.exe` (the host, with the icon in the notification area) | `%LOCALAPPDATA%\Programs\Proton Drive (pdfs)` |
| Start at sign-in | `Proton Drive (pdfs)` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` |
| Start menu | **Proton Drive** opens the folder, or the sign-in window |
| Install markers | `HKCU\Software\narl\pdfs` |

Your files, the local database, the cache and the log are not part of the install. Where they
are is in [Configuration](CONFIGURATION.md#file-locations).

Once somebody has signed in, the host also adds **Proton Drive** to Explorer's navigation pane. The
uninstaller takes it out again.

## Updating

Run the newer installer over the old one. It stops the running host, replaces the
files, and starts the host again. The session, the folder and what is queued stay as they are.

## Uninstalling

Uninstall **Proton Drive (pdfs)** in **Settings → Apps → Installed apps**, or:

```powershell
msiexec /x pdfs-host-x64.msi /qn
```

The uninstall stops the host and turns `Proton Drive` back into a plain folder
(`pdfs-host unregister`). What happens to the files in it:

- Files that were downloaded stay, as ordinary files.
- Files that were online only stay as empty stand-ins that cannot be opened. Delete them, or
  reinstall to get their content back.
- Changes still waiting in the queue are not uploaded. Run `pdfs-host status` before you
  uninstall, and wait until nothing is waiting.

The session stays in Credential Manager and the local database stays in `%LOCALAPPDATA%`, so a
reinstall picks up where you left off. To remove them too, run `pdfs-host logout` before you
uninstall, then delete `%LOCALAPPDATA%\narl\proton-drive-linux` and
`%APPDATA%\narl\proton-drive-linux`.

## Build from source

You need Rust 1.99 or newer (`rustup` with the `x86_64-pc-windows-msvc` toolchain) and the
Visual Studio Build Tools with the C++ workload.

```powershell
git clone https://github.com/narrrl/proton-drive-windows.git
cd proton-drive-windows
cargo build --release -p pdfs-host
```

The binaries are `target\release\pdfs-host.exe` and `target\release\pdfs-hostw.exe`. Run them in
place:

```powershell
target\release\pdfs-host.exe login
target\release\pdfs-host.exe            # serves the folder until Ctrl+C
```

A host run from the build folder is not started at sign-in, and `login` does not start it for
you. The [development guide](DEVELOPMENT.md) has more.

## Building the installer

With the [WiX Toolset](https://wixtoolset.org) 6 as a .NET tool:

```powershell
dotnet tool install --global wix --version 6.0.2
.\packaging\build-msi.ps1
```

The script builds the release binaries and writes `target\pdfs-host-x64.msi`. On an ARM64 PC, run it
with `-Arch arm64`.
