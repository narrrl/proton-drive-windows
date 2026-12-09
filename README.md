# Proton Drive for Windows

An unofficial Proton Drive client for Windows, written in Rust. It shows My files in Explorer
through the Windows Cloud Files API, the API OneDrive uses: files appear as placeholders,
open on demand, and can be kept on the device or freed again.

**Status: planning.** Nothing installs yet. The plan and its progress are in
[proton-drive-linux/docs/WINDOWS.md](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md).

## How the code is split

The mounted-files service, the local store and the Drive client are shared with the Linux
client and live in [proton-drive-linux](https://github.com/narrrl/proton-drive-linux)
(`pdfs-core`, `pdfs-store`, `pdfs-drive`, `pdfs-vfs`). They build for Windows there, and CI
tests them on a Windows runner.

This repository holds what only Windows needs:

| Part | What it does |
|---|---|
| `pdfs-cfapi` | The Cloud Files adapter: registers the sync root and answers the OS callbacks (list a folder, fetch bytes, delete, rename) through the shared `pdfs-vfs` services |
| Windows host | The daemon as a per-user background process, control over a named pipe, credentials in the Windows Credential Manager |
| Installer | The MSIX or MSI package and its signing |

Steps 1 to 5 of the plan change the shared crates and land in proton-drive-linux. Steps 6 to 8
(the adapter, the host and the installer) land here.

## Names

| What | Name |
|---|---|
| This repository | `proton-drive-windows` |
| Installer for Proton accounts | `proton-drive-windows` |
| Installer for [Axion](https://github.com/narrrl/axion), the self-hosted server | `axion-drive-windows` |

The Axion build is the same program built with the `axion` feature, as on Linux, where the
packages are `proton-drive-for-linux` and `axion-drive-linux`.

## License

MIT. See [LICENSE](LICENSE).

This project is not affiliated with or endorsed by Proton AG.
