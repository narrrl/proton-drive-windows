# Roadmap

What is left for the Windows client, as of 2026-12-24. What works today is in the
[changelog](CHANGELOG.md). The steps that led here are in the Linux repository's
[Windows plan](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md). Nothing here
has a date.

- [Before the first release](#before-the-first-release)
- [After the first release](#after-the-first-release)
- [Compared with the Linux client](#compared-with-the-linux-client)

## Before the first release

| Item | State | Notes |
|---|---|---|
| Move to the shared crates of Linux 4.4.4 | Waiting for its tag | The pinned commit is older than the fixes B119, B352 to B355, B357 and B358 of the Linux client. They cover lost or doubled changes in the upload queue and in renames. Set the four `rev`s in `Cargo.toml` |
| `proton-drive-rs` after 0.18.0 | Waiting for its release | An edit could replace a revision another device made at the same moment, when a small upload falls back to the block upload |
| Test on a real PC with a real account | Not done | See the list below. CI covers everything else against a simulated Drive |
| Is a rename durable when it returns? | Open | NTFS journals it, but nobody has checked a power loss. `MoveFileExW` with `MOVEFILE_WRITE_THROUGH` is the alternative |
| Code signing | Needs a certificate | Without one, SmartScreen warns at the first start. The release workflow has no signing step yet |
| The publish job of the release workflow | Never ran | Everything before it runs on a manual start. The job itself runs only for a tag |
| Version, changelog, tag | Not done | See [Releasing](DEVELOPMENT.md#releasing) |

**The test on a real PC.** Use an account that holds no data you cannot lose.

1. Install as a user without administrator rights. The sign-in window opens at the end.
2. Sign in with a second factor, and once with a mailbox password. A CAPTCHA may appear.
3. Check the entry in Explorer's navigation pane, its icon, and the cloud icons on files.
4. Open, edit, rename, move and delete files, from Explorer and from Office. Compare with the web app.
5. Change the same files in the web app, and see them change in the folder.
6. Keep a folder on the device, free it again, and read a large file without downloading all of it.
7. Use every entry of the notification area menu.
8. Lose the network during an upload, work offline, and get the network back.
9. Let the PC sleep during an upload, and restart it with changes waiting.
10. Update over an installed version, then uninstall while the folder is in use.

## After the first release

In the order that helps most people first:

| Item | Notes |
|---|---|
| Tell the user about a new version | The Linux client already checks for updates; the Windows host does not use it. A winget package could follow |
| Public links, sharing and "Shared with me" | The logic is in `pdfs-fuse` on Linux and has to move into a shared crate first |
| Trash and earlier versions | Same |
| Synced folders | Sync an ordinary folder such as Documents. `pdfs-sync` is not built for Windows today. Its local side needs Windows file identities and a change watcher |
| A settings window | Cache size, bandwidth limits, the folder's place. Today these are in `config.json` |
| Search | The index is shared; the host does not answer searches |
| The full `pdfs` command line | `pdfs-cli` depends on `pdfs-fuse` and `pdfs-daemon`, which are Linux only |
| ARM64 build | CI and the installer are x64 only |
| Photos | Proton Gallery already runs on Windows, so a second photo app here may not be worth it |
| Acceptance suite on Windows | `pdfs-acceptance` drives a mounted Linux client. Its cases could run against the sync root |
| Translations | The tray menu and the sign-in window are English only |

## Compared with the Linux client

| | Linux | Windows |
|---|---|---|
| My files as a folder, on-demand files, offline changes | Yes | Yes |
| Keep on this device, free up space | Yes | Yes, in Explorer's menu |
| Tray, sign-in window, pause | Yes | Yes |
| Sharing, trash, versions, search, activity | Yes | No |
| Synced folders and computers | Yes | No |
| Photos | Yes | No |
| Desktop app | Yes (GTK) | No |
| Packages | deb, rpm, AppImage, AUR, COPR, Nix | MSI and portable zip, no release yet |

The host answers five requests of the shared control protocol (`Status`, `Pin`, `Unpin`, `ListPins`
and `SetSyncPaused`), out of well over a hundred. A desktop app or the full command line can only
show what the host answers.

Most of the missing answers are written already, as methods of the Linux daemon's `Core` in
`pdfs-fuse`. Moving a feature into a service crate, as was done for reads, listings and the upload
queue, gives it to Windows and makes the Linux daemon smaller at the same time.
