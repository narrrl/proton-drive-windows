# Changelog

All notable changes to the Windows client. Format follows
[Keep a Changelog](https://keepachangelog.com/1.1.0/); versions follow semver. There is no
release yet; everything below is in the installer that CI builds from `main`.

The shared crates change in [proton-drive-linux](https://github.com/narrrl/proton-drive-linux);
its [changelog](https://github.com/narrrl/proton-drive-linux/blob/main/docs/CHANGELOG.md) has
those changes.

## [Unreleased]

### Added

- **My files as a Cloud Files sync root** in `%USERPROFILE%\Proton Drive`. Folders list when
  opened, and files download when read, a block at a time. Names Windows cannot hold are shown
  with a reversible escape ([#1](https://github.com/narrrl/proton-drive-windows/pull/1)).
- **Changes in the folder upload.** Deletes, renames and moves are reported by Windows, and can
  be refused when Drive would refuse them. New files and folders, and edits to downloaded files,
  are found by watching the folder. Every change is queued on disk first ([#2](https://github.com/narrrl/proton-drive-windows/pull/2), [#3](https://github.com/narrrl/proton-drive-windows/pull/3)).
- **Changes on Drive show in the folder.** New items, edits, renames, moves and deletes made
  elsewhere are applied within about 15 seconds. An edit made elsewhere drops the old bytes; our
  own uploads change nothing ([#4](https://github.com/narrrl/proton-drive-windows/pull/4)).
- **Always keep on this device, and free up space,** from Explorer's menu or with
  `pdfs-host pin` and `unpin`. Pinning a folder Windows never listed keeps all of it ([#5](https://github.com/narrrl/proton-drive-windows/pull/5), [#7](https://github.com/narrrl/proton-drive-windows/pull/7)).
- **`pdfs-host`,** the per-user process: sign-in with 2FA, mailbox password and CAPTCHA, the
  session in Credential Manager, one host per user, a log file, and a link check that holds
  uploads while Drive cannot be reached ([#6](https://github.com/narrrl/proton-drive-windows/pull/6)).
- **`pdfs-host status`, `pin`, `unpin` and `pins`** over a named pipe ([#7](https://github.com/narrrl/proton-drive-windows/pull/7)).
- **A per-user installer** (MSI) that starts the host at sign-in, adds Start menu entries, and
  turns the folder back into a plain folder when uninstalled. **`pdfs-host stop`** and
  **`pdfs-host unregister`** ([#8](https://github.com/narrrl/proton-drive-windows/pull/8)).
- **The host starts without a network.** It ended at once when Drive could not be reached. Now files
  on this device open, and changes wait for the link ([#12](https://github.com/narrrl/proton-drive-windows/pull/12)).
- **Status tells the whole state:** changes that keep failing and why, changes Drive did not take, and
  a session that Proton ended ([#12](https://github.com/narrrl/proton-drive-windows/pull/12)).

- **An icon in the notification area.** It shows whether everything is uploaded, waiting, paused,
  offline or failing. Its menu opens the folder and the log, pauses, lists the changes that keep
  failing, and signs in and out ([#13](https://github.com/narrrl/proton-drive-windows/pull/13)).
- **A sign-in window,** with 2FA, mailbox password and CAPTCHA. It opens at the end of the install, and
  replaces the console and its Start menu entry ([#13](https://github.com/narrrl/proton-drive-windows/pull/13)).
- **`pdfs-host pause` and `resume`** ([#13](https://github.com/narrrl/proton-drive-windows/pull/13)).
- **`pdfs-host reset`** sets the folder of an earlier account aside ([#13](https://github.com/narrrl/proton-drive-windows/pull/13)).
- **Proton Drive in Explorer's navigation pane,** with its icon ([#14](https://github.com/narrrl/proton-drive-windows/pull/14)).
- **A portable zip** next to the installer, for running without installing. Both start on a PC without
  the Visual C++ redistributable ([#15](https://github.com/narrrl/proton-drive-windows/pull/15)).
- **Trash, earlier versions, sharing, public links, "Shared with me", invitations and search** as
  commands of `pdfs-host`. The [command-line reference](CLI.md) has them all.
- **A trash window,** opened from the icon's menu. It lists what is in the trash and where it was, restores
  it, and deletes it for good after asking ([#24](https://github.com/narrrl/proton-drive-windows/pull/24)).
- **A settings window,** opened from the icon's menu. It sets the size of the cache and the bandwidth limits
  without a restart ([#20](https://github.com/narrrl/proton-drive-windows/pull/20), [#23](https://github.com/narrrl/proton-drive-windows/pull/23)).
- **Bandwidth limits** for uploads and downloads, in the settings or with **`pdfs-host limit`**. Opening
  a file counts as a download ([#23](https://github.com/narrrl/proton-drive-windows/pull/23)).
- **Recent activity** in the icon's menu, and **`pdfs-host activity`**: what was sent to Drive lately
  ([#23](https://github.com/narrrl/proton-drive-windows/pull/23)).
- **A notice about new versions,** for those who turn it on in the settings. The app then asks GitHub
  once a day, tells you once, and keeps an entry in the menu that opens the release page
  ([#20](https://github.com/narrrl/proton-drive-windows/pull/20)).
- **Builds for ARM64 PCs,** tested on one like the x64 builds ([#21](https://github.com/narrrl/proton-drive-windows/pull/21)).
- **`pdfs-host --version`** ([#15](https://github.com/narrrl/proton-drive-windows/pull/15)).

### Changed

- **A file that is not what its author signed is refused** with an error, before any of its content
  is used. A file over 200 MB takes longer to open for the first time (proton-sdk 0.20).
- **Downloads take less processor time,** and a folder with many files opens their details on all
  processor cores (proton-sdk 0.19.2).
- **The host stays when it cannot serve the folder,** says why, and tries again each minute. It used to
  end, with the reason only in the log ([#13](https://github.com/narrrl/proton-drive-windows/pull/13)).

### Fixed

- **An empty folder works.** Windows refused every program in the folder of an empty Drive, and in every
  empty folder from Drive ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A program that only adds to a file has its changes uploaded.** Windows goes on calling such a file
  unchanged, as with many logs ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file moved into a folder made a moment ago is moved on Drive too** ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **An edit that is still uploading keeps its bytes** when Drive reports a change of the same file. The file
  could become online-only with the size it had before ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A new file no longer shows twice for a while,** the second time under a name with an escape in it, when it
  was renamed as it was uploaded or another file took its place just before the host ended ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file moved to another folder under a new name arrives there** when that folder has a file of the old name.
  It was tried again for ever ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file renamed twice in a row keeps the second name.** An older answer from Drive could give it the first
  one back for a moment, and a program that used the new name did not find it ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A new file is no longer deleted on Drive along with an old one of the same name.** It could happen when the
  old one was deleted as it was uploaded, and the host was started again before Drive heard of it
  ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file renamed over a file just written keeps its content.** Drive could get the bytes of the file it
  replaced ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file deleted as Drive reported a change of it no longer comes back.** What was saved under its name after
  that did not reach Drive, and the file could not be renamed ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **An edit to a file Drive no longer has is uploaded as a new file.** It stayed on the PC only ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file renamed as the host starts no longer deletes another one on Drive** that had the name before and was
  renamed while no host ran ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file open in a program when it is renamed on Drive goes where it belongs.** The host tried the first new name
  again and again, and moved the file back to it after the user had moved it on ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A file renamed over one made a moment ago gets no conflict name.** The rename and the upload of the new file could
  pass each other, and Drive then had both ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **The host can be killed at any moment.** Test runs that do so found crashes that lost a save, made a conflict
  copy or left a file under its old name. The fixes in the shared crates are B384 to B412 there ([#26](https://github.com/narrrl/proton-drive-windows/pull/26)).
- **A rename made just as the host started could be undone on Drive,** while the folder on the PC kept the
  new name until the next start ([#22](https://github.com/narrrl/proton-drive-windows/pull/22)).
- **Fixes from the Linux client for the upload queue.** They cover files that could end up empty, doubled or
  with an old name when a change met an upload or a lost connection, and an edit from another device that
  could be replaced (B119, B352 to B355, B357, B358, B364, B365, B367 and B368 there).
- **Built on the Linux client 4.5.0 and proton-sdk 0.19.** From there: a change on Drive is no longer
  missed when the host stops while it takes it in or cannot write it to its database (B57, B361), and a new
  file renamed while it uploads is no longer listed twice (B380). Large folders open faster (B379).
- **Signing in with another account no longer mixes two accounts.** The files of the first one could be
  taken for changes and uploaded to the second. The host now refuses until the earlier folder is set
  aside ([#13](https://github.com/narrrl/proton-drive-windows/pull/13)).
- **Renaming a file no longer transfers it again.** Every renamed file was uploaded once more as a new
  revision, and an online-only file was downloaded whole for that ([#12](https://github.com/narrrl/proton-drive-windows/pull/12)).
- **Saving a file no longer leaves a conflict copy.** Many programs save by writing the file anew. The
  save went to a second file named `(sync-conflict …)`, and the file on Drive kept its old content
  ([#12](https://github.com/narrrl/proton-drive-windows/pull/12)).
- **Changes made while the host was not running reach Drive.** Edits, new items, renames and moves
  are found at the next start, and also when more changed at once than Windows could report. An item
  deleted while the host was off comes back; delete it again to delete it on Drive ([#12](https://github.com/narrrl/proton-drive-windows/pull/12)).
- **A change Drive did not take is tried again** instead of being dropped until the next edit
  ([#12](https://github.com/narrrl/proton-drive-windows/pull/12)).
- **A rename on Drive never replaces a local file that is not uploaded yet**
  ([#12](https://github.com/narrrl/proton-drive-windows/pull/12)).
- **A fresh checkout builds again.** The shared crates followed the Linux client's `main`, which had
  moved on. They are pinned to one commit now, `Cargo.lock` is checked in, and the SDK is
  proton-sdk 0.18.
- **A restarted host knows the files it made before.** After a restart, deletes, renames and
  edits of earlier files were refused, and changes on Drive in their folders were left out ([#9](https://github.com/narrrl/proton-drive-windows/pull/9)).
