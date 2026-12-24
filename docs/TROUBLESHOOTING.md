# Troubleshooting

- [The log](#the-log)
- [The folder is missing or empty](#the-folder-is-missing-or-empty)
- [A file does not open](#a-file-does-not-open)
- [A change is refused](#a-change-is-refused)
- [Changes do not upload](#changes-do-not-upload)
- [Changes from other devices do not show](#changes-from-other-devices-do-not-show)
- [Sign-in fails](#sign-in-fails)
- [Reporting a bug](#reporting-a-bug)

## The log

The host logs to `%LOCALAPPDATA%\narl\proton-drive-linux\data\host.log`. **Open the log** in the
icon's menu shows it. At a start, a log over
16 MiB is set aside as `host.log.old`. Open the log with:

```powershell
notepad "$env:LOCALAPPDATA\narl\proton-drive-linux\data\host.log"
```

For more detail, serve the folder in a console with debug logging, after stopping the background
host:

```powershell
pdfs-host stop
$env:PDFS_LOG = "debug"
pdfs-host run
```

Every callback, change and upload is then logged, in the console and in the file. Ctrl+C stops
it; start the background host again with **Proton Drive** from the Start menu.

## The folder is missing or empty

1. Run `pdfs-host status`. If it says `pdfs-host is not running`, start **Proton Drive** from
   the Start menu, and run `status` again.
2. The icon in the notification area and the end of the log say why it is not served. The host
   tries again every minute. The common causes:
   - `resume the session (run `pdfs-host login` first)`: nobody has signed in, or the session
     was removed. Choose **Sign in** in the icon's menu.
   - `the Proton Drive folder on this device belongs to another account`: sign in to that account
     again, or choose **Use this account here**, which is [`pdfs-host reset`](CLI.md#reset).
   - `register the sync root …`: the folder is not on an NTFS volume, or another program
     registered it as its own sync root.
   - `read the My files folder`: Drive could not be reached at the start. The host needs Drive
     once at each start; start it again once you are online.
3. An empty folder right after the first start fills when Explorer opens it. A folder opened
   from a script run by the host's own process does not fill: Windows sends the provider no
   callbacks for its own reads.

## A file does not open

- **"The cloud file provider is not running"**: the host is not running. Start it.
- **"The cloud operation could not be completed because of a network error"**: Drive cannot be
  reached, and the file is not on this device. `pdfs-host status` shows `Drive: not reachable`.
  Files you pin open offline.
- **"The cloud operation was unsuccessful"**: Drive refused the download, or the file could not
  be decrypted. The log has the reason.

## A change is refused

Explorer shows an error, and the item stays as it was, when the host refuses a change:

| Error | Why |
|---|---|
| The directory is not empty | A folder still holds items. Explorer deletes the items first, so one of them could not be deleted |
| Access is denied | The item is shared with you without the right to edit it, or it is read-only |
| A file with that name already exists | The new name is taken, and the item there may not be replaced |
| The file is in use | Another program has the file open; try again once it is closed |
| The cloud operation was unsuccessful | Anything else. The log has the reason |

## Changes do not upload

`pdfs-host status` shows what is waiting.

- With `Drive: not reachable`, changes wait until Drive answers again. The host checks every 10
  seconds while the link is down.
- An edit is taken once the file has been closed and quiet for half a second. A file a program
  keeps open is uploaded when that program closes it.
- A change Drive refuses is retried. The log says why it failed, with the file's path.

## Changes from other devices do not show

The host reads Drive's changes every 15 seconds. They show only in folders Explorer has opened;
a folder never opened shows Drive's state when it is first opened. A file open in a program, or
with a change not uploaded yet, is not replaced; it is updated after it is closed and uploaded.

## Sign-in fails

- **"Proton declined this sign-in (code 2028)"**: Proton blocked the attempt for now. Wait
  before trying again. If it keeps happening, sign in on the web, and mention code 2028 to Proton
  support.
- **A CAPTCHA link that does not work**: open the full link in a browser where you are not
  signed in to Proton, solve it, then choose **OK** in the window, or press Enter in
  the console.
- **Wrong 2FA code**: check the clock of the device that makes the codes.

## Reporting a bug

Open an issue at
[github.com/narrrl/proton-drive-windows/issues](https://github.com/narrrl/proton-drive-windows/issues)
with:

- your Windows version (`winver`), and the version of **Proton Drive (pdfs)** in **Settings → Apps**;
- what you did, what you expected, and what happened;
- the end of `host.log`, ideally with `PDFS_LOG=debug`. Check it for file names you would rather
  not share; it holds no passwords, keys or file content.
