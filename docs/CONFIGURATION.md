# Configuration

- [File locations](#file-locations)
- [The settings window](#the-settings-window)
- [config.json](#configjson)
- [Environment variables](#environment-variables)
- [Start at sign-in](#start-at-sign-in)
- [A second account](#a-second-account)

## File locations

The folder names are the Linux client's (`proton-drive-linux`), because the shared code chooses
them. `%LOCALAPPDATA%` is `C:\Users\<you>\AppData\Local`, and `%APPDATA%` is
`C:\Users\<you>\AppData\Roaming`.

| What | Where |
|---|---|
| Your files | `%USERPROFILE%\Proton Drive`, or the folder given with `--root` |
| Configuration | `%APPDATA%\narl\proton-drive-linux\config\config.json` |
| Local database: the tree, the upload queue, the change cursor, the pins | `%LOCALAPPDATA%\narl\proton-drive-linux\data\cache.db` |
| Log | `%LOCALAPPDATA%\narl\proton-drive-linux\data\host.log`, and `host.log.old` |
| Where the folder was last served, for `unregister` | `%LOCALAPPDATA%\narl\proton-drive-linux\data\sync-root.txt` |
| Block cache | `%LOCALAPPDATA%\narl\proton-drive-linux\cache\content` |
| Session | Windows Credential Manager, a generic credential for the service `proton-drive-linux` |
| Programs | `%LOCALAPPDATA%\Programs\Proton Drive (pdfs)` |

The database and the queue can hold the only copy of a change that is not uploaded yet. Do not
delete `%LOCALAPPDATA%\narl\proton-drive-linux\data` while `pdfs-host status` shows changes
waiting.

## The settings window

**Settings** in the menu of the icon in the notification area changes the settings most people
need. They apply at once, also to what is uploading or downloading.

| Setting | Key in `config.json` |
|---|---|
| Cache for files read online, in GiB. `0` means no limit | `cache_budget` |
| Upload limit and download limit, in MiB per second. `0` means no limit | `upload_limit`, `download_limit` |
| Tell me when a new version is out | `update_check` |

A new version is told once, in a notification. After that the menu has **Get version …**, which opens
its page. Nothing is downloaded or installed by itself.

## config.json

The host reads the same `config.json` as the Linux client, and uses these keys. Others are
ignored on Windows. Stop and start the host after a change made in the file.

| Key | Default | What it does |
|---|---|---|
| `cache_budget` | `5368709120` (5 GiB) | Soft limit of the block cache, in bytes. `0` means no limit. Downloaded files in the folder do not count toward it |
| `upload_limit` | `0` | Upload cap in bytes per second, shared by all uploads. `0` means no limit |
| `download_limit` | `0` | The same for downloads. Opening a file counts. A file being opened waits at most 30 seconds for its turn, so a cap below about 140 KiB/s is not held exactly |
| `update_check` | `false` | Ask GitHub once a day whether a newer version is out |
| `small_uploads` | `true` | Upload a small file in one request instead of in blocks |

For example:

```json
{
  "cache_budget": 10737418240
}
```

## Environment variables

| Variable | What it does |
|---|---|
| `PDFS_LOG` | What the log records, as a [`tracing` filter](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html). Default `info`. `PDFS_LOG=debug` records every callback and change; `PDFS_LOG=info,pdfs_cfapi=debug` only the adapter's |
| `PDFS_INSTANCE` | Run a separate instance, with its own folders, session, pipe and single-instance lock. See [a second account](#a-second-account) |

To set one for the host started at sign-in, set it for your user (**Settings → System → About →
Advanced system settings → Environment Variables**, the upper list), then sign out and in again.

## Start at sign-in

The installer adds `Proton Drive (pdfs)` to `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
To keep the host from starting at sign-in, turn off **Proton Drive (pdfs)** in **Settings → Apps
→ Startup**, or in Task Manager's **Startup apps**. Start it by hand with **Proton Drive** from
the Start menu.

## A second account

`PDFS_INSTANCE` names a separate instance. With `PDFS_INSTANCE=work`:

- the folders end in `proton-drive-linux-work`, and the session is kept for
  `proton-drive-linux-work`;
- the host has its own pipe and lock, so it runs next to the default one;
- it needs its own folder: pass `--root`.

```powershell
$env:PDFS_INSTANCE = "work"
pdfs-host login
pdfs-host run --root "$env:USERPROFILE\Proton Drive (work)"
```

The installer's start at sign-in only starts the default instance. Two folders served at once
are not tested yet.
