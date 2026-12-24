# Command-line reference

`pdfs-host.exe` is both the host and the commands that talk to it. The installer puts it in
`%LOCALAPPDATA%\Programs\Proton Drive (pdfs)`. That folder is not on `PATH`; add it, or call
the program by its full path:

```powershell
$env:PATH += ";$env:LOCALAPPDATA\Programs\Proton Drive (pdfs)"
```

Messages and errors are in English. Every command exits with a non-zero status when it fails.

| Command | What it does |
|---|---|
| [`login`](#login) | Sign in, and start the host |
| [`logout`](#logout) | Forget the session |
| [`run`](#run) | Serve the folder in this console |
| [`status`](#status) | What the running host is doing |
| [`pin`](#pin-and-unpin) | Keep a file or folder on this device |
| [`unpin`](#pin-and-unpin) | Free a file's or folder's space |
| [`pins`](#pins) | List what was pinned with `pin` |
| [`stop`](#stop) | Stop the running host |
| [`unregister`](#unregister) | Stop the host and turn the folder back into a plain folder |

`pdfs-hostw.exe` takes no commands. It does what `pdfs-host run` does, with no window, and logs
only to the [log file](TROUBLESHOOTING.md#the-log). It is what starts at sign-in.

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

`--server` signs in to a self-hosted [Axion](https://github.com/narrrl/axion) server instead of
Proton. The choice is saved in [`config.json`](CONFIGURATION.md#configjson) and used from then
on. A plain `http://` server gets a warning: the session tokens cross the network unencrypted.

When the sign-in succeeds and `pdfs-hostw.exe` sits next to `pdfs-host.exe` (an installed
copy), the running host is stopped and started again on the new session. A build run from the
source tree says to run `pdfs-host` instead.

## logout

```
pdfs-host logout
```

Removes the session from Credential Manager. A running host keeps its session until it stops;
run [`stop`](#stop) as well.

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

## stop

```
pdfs-host stop
```

Asks the running host to stop, and waits up to 60 seconds until it has. Prints
`pdfs-host is not running.` when none runs. It starts again at the next sign-in to Windows, or
with **Proton Drive** from the Start menu.

## unregister

```
pdfs-host unregister
```

Stops the host and turns the Proton Drive folder back into a plain folder. The uninstaller runs
it. What happens to the files is in [Installation → Uninstalling](INSTALL.md#uninstalling). The
next start of the host makes it a Proton Drive folder again.
