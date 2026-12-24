# Command-line reference

`pdfs-host.exe` is both the host and the commands that talk to it. The installer puts it in
`%LOCALAPPDATA%\Programs\Proton Drive (pdfs)`. That folder is not on `PATH`; add it, or call
the program by its full path:

```powershell
$env:PATH += ";$env:LOCALAPPDATA\Programs\Proton Drive (pdfs)"
```

Messages and errors are in English. Every command exits with a non-zero status when it fails.
`pdfs-host --version` prints the version, and `--help` the commands.

| Command | What it does |
|---|---|
| [`login`](#login) | Sign in, and start the host |
| [`logout`](#logout) | Forget the session |
| [`run`](#run) | Serve the folder in this console |
| [`status`](#status) | What the running host is doing |
| [`pin`](#pin-and-unpin) | Keep a file or folder on this device |
| [`unpin`](#pin-and-unpin) | Free a file's or folder's space |
| [`pins`](#pins) | List what was pinned with `pin` |
| [`search`](#search) | Find files and folders by name |
| [`trash`, `restore`, `delete-forever`, `empty-trash`](#trash) | What was deleted |
| [`versions`](#versions) | Earlier versions of a file |
| [`share`, `members`, `share-role`, `unshare`, `public-link`, `shared`](#sharing) | What you share with others |
| [`shared-with-me`, `shared-get`, `leave`, `invitations`](#shared-with-you) | What others share with you |
| [`activity`](#activity) | What was sent to Drive lately |
| [`limit`](#limit) | Cap uploads and downloads |
| [`pause`](#pause-and-resume) | Hold changes back |
| [`resume`](#pause-and-resume) | Let them go on |
| [`stop`](#stop) | Stop the running host |
| [`reset`](#reset) | Set the folder of an earlier account aside |
| [`unregister`](#unregister) | Stop the host and turn the folder back into a plain folder |

`pdfs-hostw.exe` takes no commands. It serves the folder with an
[icon in the notification area](GETTING_STARTED.md#the-icon-in-the-notification-area), and logs
only to the [log file](TROUBLESHOOTING.md#the-log). Started again while it runs, it opens the
folder, or the sign-in window when nobody has signed in. With `--background`, which is how it starts
at sign-in, it opens nothing by itself.

## login

```
pdfs-host login [--server <url>] [<username>]
```

Signs in and stores the session in Windows Credential Manager. It asks for what it needs:

1. The username (your Proton email), if it is not given.
2. The password, which is not echoed.
3. A 2FA code, only for an account with two-factor authentication.
4. The mailbox password, only for an account with a separate one. It is remembered.
5. A CAPTCHA, only if Proton asks for one. The command prints a link to solve in your browser,
   then waits for Enter.

When the sign-in succeeds and `pdfs-hostw.exe` sits next to `pdfs-host.exe` (an installed
copy), the running host is stopped and started again on the new session. A build run from the
source tree says to run `pdfs-host` instead.

## logout

```
pdfs-host logout
```

Removes the session from Credential Manager. A running host keeps its session until it stops;
run [`stop`](#stop) as well, or use **Sign out** in the icon's menu, which does both.

## run

```
pdfs-host [run] [--root <folder>]
```

Serves the folder until Ctrl+C or [`stop`](#stop), logging to the console and to the log file.
`run` is the default when no command is given.

- `--root` serves another folder than `%USERPROFILE%\Proton Drive`. It must be on an NTFS
  volume, and is made when missing. Use an empty folder: files already in it are not uploaded.
- Only one host runs per user. A second one exits at once, saying so.
- When nobody has signed in, it exits with `resume the session (run `pdfs-host login` first)`.

At the end it stops taking changes, gives the upload queue up to 20 seconds, and saves the
session's refreshed tokens. What is still queued is uploaded at the next start.

## status

```
pdfs-host status
```

```
Account:  you@proton.me
Folder:   C:\Users\you\Proton Drive
Drive:    reachable
Cache:    1.2 GiB of 5.0 GiB
Pinned:   3
Waiting:  2 uploads, 0 other changes
```

- **Drive** is `not reachable` while the host cannot reach Drive. Changes wait, and files that
  are not on this device cannot be opened. It says so when Proton ended the session, which only
  `pdfs-host login` repairs.
- **Cache** is the host's own block cache. Downloaded files in the folder do not count toward
  it; Windows keeps those in the files themselves.
- **Waiting** counts changes queued but not on Drive yet: uploads of new and edited files, and
  other changes (new folders, renames, moves, deletes).
- **Paused** shows only while the sync is [paused](#pause-and-resume).
- **Failing** shows only when changes keep failing or Drive did not take them: how many, and why
  one of them failed. They are tried again.

Fails with `pdfs-host is not running` when no host runs.

## pin and unpin

```
pdfs-host pin <path>
pdfs-host unpin <path>
```

`pin` is Explorer's **Always keep on this device**: it downloads the file, or everything in the
folder, and keeps it. `unpin` is **Free up space**: it drops the downloaded bytes. A file with a
change that is not uploaded yet keeps its bytes.

`<path>` is a file or folder in the Proton Drive folder:

- a path that exists from the current folder (`pdfs-host pin .\Documents` in the Proton Drive
  folder), or an absolute path;
- otherwise, a path below the Proton Drive folder (`pdfs-host pin Documents\Taxes` from
  anywhere).

The command returns when everything is downloaded or freed. For a large folder that can take
longer than the two minutes the command waits: it then reports a timeout, and the host goes on
downloading.

## pins

```
pdfs-host pins
```

Lists what was pinned with `pin`, by its path below the Proton Drive folder. Items pinned in
Explorer are kept as well, but are not listed yet.

## search

```
pdfs-host search <words> [--limit <n>]
```

Finds files and folders by name, and prints their paths below the Proton Drive folder. It knows
the folders that were listed on this device, not what is only on Drive.

## trash

```
pdfs-host trash [--folder <uid>]
pdfs-host restore <uid>...
pdfs-host delete-forever <uid>...
pdfs-host empty-trash
```

`trash` lists what is in the trash of Proton Drive, with the uid of each item in brackets. The other
commands take that uid. `--folder` shows what a trashed folder holds. A restored item shows in the
folder again within about 15 seconds.

`delete-forever` and `empty-trash` delete for good, at once and without asking. **View the trash** in the
icon's menu does the same in a window, and asks first.

## versions

```
pdfs-host versions list <path>
pdfs-host versions restore <path> <id>
pdfs-host versions save <path> <id> <new file>
pdfs-host versions rm <path> <id>
```

`list` shows the versions Drive keeps of a file, with the id of each in brackets; `*` marks the
current one. `restore` makes an earlier version the current one. `save` writes a version to another
file, which must not exist yet. `rm` deletes a version for good, without asking.

`<path>` is the same as for [`pin`](#pin-and-unpin). A file that is not uploaded yet has no versions,
and cannot be shared.

## Sharing

```
pdfs-host share <path> <email>... [--role viewer|editor|admin] [--message <text>]
pdfs-host members <path>
pdfs-host share-role <path> <id> member|proton|external viewer|editor|admin
pdfs-host unshare <path> [<id> member|proton|external]
pdfs-host public-link create <path> [--role viewer|editor] [--password <text>] [--expires <seconds since 1970>]
pdfs-host public-link remove <path> <id>
pdfs-host shared
```

`share` invites people by email, as viewers when no role is given. `members` lists who has access,
the open invitations and the public link; `share-role` and `unshare` take the id and the first word
of its lines. `unshare` without an id removes everybody and the public link. `shared` lists what you
share.

A password on the command line can end up in the history of the shell.

## Shared with you

```
pdfs-host shared-with-me [<uid>]
pdfs-host shared-get <uid> <new file>
pdfs-host leave <uid>
pdfs-host invitations list
pdfs-host invitations accept <id>
pdfs-host invitations reject <id>
```

What others share with you is not in the Proton Drive folder. `shared-with-me` lists it, or a folder
in it, and `shared-get` downloads a file of it. `leave` ends your access.

## activity

```
pdfs-host activity [--limit <count>]
```

Lists what the host sent to Drive, newest first: uploads, deletes, restored versions, and changes that
ended differently than asked, such as a new file whose name was taken. The host keeps the latest entries,
also over a restart. The icon's menu has the same as **Recent activity**.

Changes made on other devices are not listed.

## limit

```
pdfs-host limit [--up <rate>] [--down <rate>]
```

Caps uploads and downloads. A rate is a number of bytes per second, with `K`, `M` or `G` for KiB, MiB or
GiB, such as `500K` or `2M`. `0` removes a cap, and a cap that is not given stays. It applies at once and is
kept. Without options, the command prints the caps. The [settings window](CONFIGURATION.md#the-settings-window)
has the same.

## pause and resume

```
pdfs-host pause
pdfs-host resume
```

`pause` holds changes back in both directions: what changes in the folder waits in the queue, and
what changes on Drive does not show. Files that are online only still open. The pause lasts until
`resume`, also over a restart. The icon's menu has the same.

## stop

```
pdfs-host stop
```

Asks the running host to stop, and waits up to 60 seconds until it has. Prints
`pdfs-host is not running.` when none runs. It starts again at the next sign-in to Windows, or
with **Proton Drive** from the Start menu.

## reset

```
pdfs-host reset
```

The folder on this device belongs to the account that first used it, and the host refuses to serve
it for another one. `reset` stops the host, renames the folder to `Proton Drive (earlier account)`,
and removes the local database and cache, so the next start makes a new folder. Nothing changes on
Drive. Downloaded files stay in the renamed folder; files that were online only do not open there.

It refuses while changes of the earlier account are not uploaded. The icon's menu has the same as
**Use this account here**.

## unregister

```
pdfs-host unregister
```

Stops the host and turns the Proton Drive folder back into a plain folder. The uninstaller runs
it. What happens to the files is in [Installation → Uninstalling](INSTALL.md#uninstalling). The
next start of the host makes it a Proton Drive folder again.
