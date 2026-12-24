# Security model

This page explains what protects your files and account when you use this client, what it keeps
on your computer, and what it does not protect against. It is a summary for users. To report a
vulnerability, see [SECURITY.md](../SECURITY.md).

This is an unofficial hobby project, not a Proton product, and a preview. It has had no
independent security audit. The source is open under the MIT license, so you can read and build
all of it yourself.

## Encryption

Proton Drive is end-to-end encrypted, and this client does not change that:

- **Files and names are encrypted on this computer before they are uploaded,** and decrypted on
  this computer after they are downloaded. Proton never receives your keys or the content of your
  files.
- **The cryptography comes from the SDK, not from this client.** The client uses
  [`proton-sdk` and `proton-drive-rs`](https://github.com/narrrl/proton-sdk-rs), a Rust port of
  Proton's official C# and TypeScript Drive SDKs. OpenPGP is done by the
  [rPGP](https://github.com/rpgp/rpgp) library. The client itself does not implement any
  encryption.
- **Your password is not sent to Proton.** Sign-in uses Proton's SRP protocol, which proves that
  you know the password without sending it.

## What is kept on this computer

| What | Where | Protected by |
|---|---|---|
| Session tokens and the key passphrases | Windows Credential Manager | Windows' protection of your credentials (DPAPI) and your sign-in |
| Your password | Nowhere | — |
| Downloaded files | In `%USERPROFILE%\Proton Drive`, as plain files | Your user account's file permissions only: **not encrypted** |
| The block cache and changes waiting to upload | `%LOCALAPPDATA%\narl\proton-drive-linux\cache\content` | Your user account's file permissions only: **not encrypted** |
| File and folder names, the folder tree, the upload queue | `%LOCALAPPDATA%\narl\proton-drive-linux\data\cache.db` | Your user account's file permissions only: **not encrypted** |
| Settings | `%APPDATA%\narl\proton-drive-linux\config\config.json` | No secrets are stored here |
| The log | `%LOCALAPPDATA%\narl\proton-drive-linux\data\host.log` | File names and paths, never passwords, keys or content |

Downloaded files are ordinary files, so programs can open them. **The client assumes that your
disk is encrypted** (BitLocker or Device Encryption). On an unencrypted disk, someone who has the
powered-off computer can read the downloaded files and the names in your Drive.

The mailbox password of a two-password account is remembered in Credential Manager, so the host
can start at sign-in without asking.

## Who can use the client

- **Only processes of your own user reach the host.** It listens on a named pipe that takes no
  connections from other computers (`PIPE_REJECT_REMOTE_CLIENTS`). Windows' default security for
  a pipe lets only its creator, administrators and SYSTEM write to it. The host creates the
  pipe's first instance itself, so no other program can listen under its name first.
- **One host per user.** A lock in your session's own namespace keeps a second one from
  starting.
- Any program that runs as your user can read, change and delete files in the Proton Drive
  folder, the same as in any other folder you own. It is your Proton Drive, not a copy: a deleted
  file is moved to the Proton Drive trash, where you can restore it.

## Network connections

The client connects only to **Proton**, for the Drive and account API. The CAPTCHA page, when Proton asks for one, is opened in your own
browser. The host also asks Drive for one folder every minute, to tell whether Drive can be
reached.

If you turn on **Tell me when a new version is out** in the settings, it also asks **GitHub** once a day
for the latest release. GitHub then sees your network address and the version of the app, and
nothing about your account. It is off unless you turn it on.

There is no telemetry and no analytics.

## What this client does not protect against

- **Malware running as your user.** It can read the downloaded files and the cache, talk to the
  host through its pipe, and change your Drive through the folder, as it can with any data you
  have access to.
- **The page file.** Keys and decrypted data are in ordinary memory and can be written to the
  page file. BitLocker on the system drive covers it.
- **Search indexing.** Windows Search may index downloaded files and their names, like any file
  in your profile.

## The installer

The MSI is built by GitHub Actions from the repository's source and is **not signed** yet.
Download it only from this repository's CI runs.
