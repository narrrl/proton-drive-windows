# Architecture

How the Windows client is put together, for contributors. Users want the
[README](../README.md) instead.

1. [Two repositories](#1-two-repositories)
2. [Crates](#2-crates)
3. [Cloud Files in one page](#3-cloud-files-in-one-page)
4. [Placeholders and their identity](#4-placeholders-and-their-identity)
5. [Listing and reading](#5-listing-and-reading)
6. [Local changes](#6-local-changes)
7. [Changes on Drive](#7-changes-on-drive)
8. [Pins](#8-pins)
9. [A restart](#9-a-restart)
10. [The host process](#10-the-host-process)
11. [The control pipe](#11-the-control-pipe)
12. [Names](#12-names)
13. [What Windows does differently](#13-what-windows-does-differently)

## 1. Two repositories

Everything that is not specific to Windows lives in
[proton-drive-linux](https://github.com/narrrl/proton-drive-linux) and is shared with the FUSE
client:

| Crate | What the Windows client takes from it |
|---|---|
| `pdfs-core` | Sign-in and the session in the keyring, `AppDirs` and `config.json`, the control protocol and its named-pipe client |
| `pdfs-store` | The SQLite store (`Db`): nodes, the upload queue, the change cursor, pins; the content cache |
| `pdfs-drive` | The `DriveApi` trait over the SDK client, and `FakeDrive`, the simulated Drive the tests use |
| `pdfs-vfs` | The platform-free services: the tree (`State`), `Listings`, `Reads`, `Namespace`, `Files`, the queue and its `Drain`, the change feed (`Changes`), the name policy (`names`), and `standalone::DriveHost` |

This repository takes them as git dependencies pinned to one commit. A change to them lands there first,
with the Linux suite and the `windows-core` CI job (which builds and tests `pdfs-vfs` on Windows)
green, and is then used here. [The development guide](DEVELOPMENT.md#working-on-the-shared-crates)
shows how to try such a change before it lands.

The plan the work follows, and what Windows turned out to do differently, are in the Linux
repository's [`docs/WINDOWS.md`](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md).

## 2. Crates

| Crate | Module | What it does | Builds on |
|---|---|---|---|
| `pdfs-cfapi` | `provider` | Answers "what is in this folder" and "these bytes of this file" from `Listings` and `Reads` | every platform |
| | `identity` | What each placeholder carries ([§4](#4-placeholders-and-their-identity)) | every platform |
| | `local` | Maps a delete, rename, new item or edit onto `Namespace` and `Files` | every platform |
| | `remote` | Turns Drive's change facts into placeholder changes | every platform |
| | `scan` | What the disk and the tree disagree on, and which side is right ([§9](#9-a-restart)) | every platform |
| | `pin` | What a pin state asks of a file | every platform |
| | `fetch` | How much of a `FETCH_DATA` range to hand over | every platform |
| | `syncroot` | Registers the root, connects the callbacks, routes them | Windows |
| | `shell` | The root's entry in Explorer's navigation pane (`StorageProviderSyncRootManager`) | Windows |
| | `watch` | `ReadDirectoryChangesW` on the root, for what Windows does not report | Windows |
| | `follow` | Applies `remote`'s changes to the root | Windows |
| | `pinning` | Reads and sets pin states, hydrates and dehydrates | Windows |
| `pdfs-host` | `run` | Starts and stops everything ([§10](#10-the-host-process)) | Windows |
| | `service` | Runs `run` on a thread behind the icon, and ends and starts it as the user signs in and out | Windows |
| | `ui` | The notification area icon, its menu, the sign-in window, the trash and the settings. `look`, `ico` and `template` hold what they show | Windows; `look`, `ico` and `template` everywhere |
| | `settings` | What the settings window changes, and how sizes and rates are read | every platform |
| | `activity` | The text of an entry of the activity log | every platform |
| | `trash` | The text of the trash window | Windows, and tests everywhere |
| | `update` | The daily check for a newer release, when the user turned it on | Windows, and tests everywhere |
| | `pause` | The pause the user asked for, kept in the store | Windows |
| | `control` | The control pipe | Windows |
| | `services` | Answers for the trash, versions, sharing, search and the activity log | Windows, and tests everywhere |
| | `args`, `cli` | The command line, and the commands that ask the running host | every platform |
| | `account` | `login` and `logout` | every platform |
| | `link` | Whether Drive can be reached | Windows |
| | `single` | One host per user, and the stop signal | Windows |

The modules that build everywhere hold the decisions, so their tests run on Linux too. The
Windows modules translate between them and the Cloud Files API.

## 3. Cloud Files in one page

A *sync root* is a folder a provider registers (`CfRegisterSyncRoot`) and then connects to
(`CfConnectSyncRoot`) with a table of callbacks. Items in it are *placeholders*: NTFS files and
folders that carry provider data and a state.

- A folder is *populated* when the provider has listed it. With the full population policy this
  root uses, Windows asks once (`FETCH_PLACEHOLDERS`) and keeps the answer.
- A file is *dehydrated* (online only) or *hydrated* (its bytes on disk). Reading a dehydrated
  range asks the provider (`FETCH_DATA`); the progressive hydration policy lets a reader go on as
  soon as its range is there.
- Each placeholder is *in sync* or not. Writing to it, or renaming it, clears the flag; the
  provider sets it again when Drive has the change.
- Each placeholder has a *pin state*, which Explorer's **Always keep on this device** and **Free
  up space** set. Windows only records it; the provider acts on it.

Windows calls back for a listing, a read, a cancelled read, a delete and a rename
(`NOTIFY_DELETE`, `NOTIFY_RENAME`, which the provider may refuse). It does not call back for a
write or a new item, and it sends the process that connected the root no callbacks for that
process's own I/O.

## 4. Placeholders and their identity

Cloud Files keeps up to 4 KiB of provider data per placeholder and hands it back with every
callback for it. `Identity` encodes:

```
pdfs2 \t <node uid> \t <mtime> \t <size> \t <revision id>
```

It names the node by uid, never by name, so it survives a rename. The mtime and size are the
revision's, which the read path checks its caches against, and the revision id is what a local
edit is conflict-checked against. Identities tagged `pdfs1` (no revision) still decode.

A new item made in the root gets an identity with the stand-in uid its create was queued under.
Once the create lands, `Local` finds the real node through the store's row for the stand-in, and
the follower moves the placeholder to the real identity.

## 5. Listing and reading

`FETCH_PLACEHOLDERS` goes to `Provider::placeholders`:

1. `Listings::fetch_exact` lists the folder from Drive, lays over what the queue has not sent
   yet, and asks for the exact size of every file the cheap listing left provisional. A
   placeholder's size cannot be corrected later without a round trip, so it has to be exact.
2. `names::Listing` gives every item its Windows name, or leaves it out with a reason
   ([§12](#12-names)).
3. The items go into the tree under the folder, and the folder is recorded as listed in the store
   ([§9](#9-a-restart)).
4. `syncroot` answers with `CfExecute(TRANSFER_PLACEHOLDERS)`.

`FETCH_DATA` goes to `Provider::data`, which is `Reads::read_range`: the shared block cache, the
block ring and read-ahead. Windows names a required range and an optional one; `fetch` serves the
required range first, in 4 KiB units up to the end of the file, then up to 8 MiB of the optional
range, so a sequential reader needs few callbacks. `CANCEL_FETCH_DATA` marks the transfer, and
the fetch stops at its next chunk.

## 6. Local changes

`Local` (in `local.rs`) takes each change by the placeholder's identity and a Windows name:

| Windows reports | `Local` | Service |
|---|---|---|
| `NOTIFY_DELETE` | `delete` | `Namespace`: unlink a file or remove a folder |
| `NOTIFY_RENAME` | `rename` | `Namespace`: rename, also across folders |
| A file placeholder out of sync (from the watch) | `commit` | `Files`: the whole file as the next revision, conflict-checked against the identity's revision |
| A new file or folder (from the watch) | `create_file`, `create_folder` | `Namespace`, then `CfConvertToPlaceholder` |
| A file that is no placeholder under a name the folder has (from the watch) | `create_file` | `Files`: the next revision of the file of that name, then `CfConvertToPlaceholder` |

A refusal goes back to Windows as an NTSTATUS, so Explorer shows an error and the item stays:
not empty, access denied, name collision, in use (`Busy`: tried again later), or unsuccessful.

The watch (`watch.rs`) listens on the root with `ReadDirectoryChangesW` and settles a path once
it has been quiet for 500 ms. A file its writer still holds fails to open with a sharing violation
and is tried again. A placeholder in sync that changed is checked for its pin state
([§8](#8-pins)).

A rename takes a file out of sync just as a write does. The watch tells them apart by
`ModifiedDataSize`, the bytes written since the file was last in sync: with none, and the length
unchanged, the file is put back in sync and nothing is transferred. A program that saves with
`CREATE_ALWAYS` makes Windows drop the placeholder, so what it leaves looks like a new file; its
name says which file it is.

A change that is refused is tried again after 15 seconds, then less and less often up to every 15
minutes, and is listed in `Problems` for `pdfs-host status` until it goes through.

Every change goes to the queue in the store first, through the services, and
`standalone::DriveHost`'s drain uploads it, the same drain the FUSE client uses.

## 7. Changes on Drive

`Remote` (in `remote.rs`) follows the root volume's change feed (`pdfs_vfs::changes::Changes`)
from the cursor in the store. For each changed node it reads the node again, updates the tree,
and reports a `Change`:

- `Create`: a new item in a folder Windows has listed.
- `Refresh`: an item whose name, place or revision changed. The placeholder takes the new
  identity; a revision made elsewhere also dehydrates the file.
- `Move`: an item renamed or moved on Drive.
- `Remove`: an item trashed or deleted.

Our own changes come back through the feed too, and must change nothing. A rename or move made
here is already in the tree. A revision this machine uploaded is one `own_sealed_rev` names, so
the placeholder takes the new identity and keeps its bytes. Only a revision made elsewhere
dehydrates. A lost cursor relists every listed folder and compares.

`Follow` (in `follow.rs`) polls `Remote` every 15 seconds and applies each change:
`CfCreatePlaceholders`, `CfUpdatePlaceholder` (with `MARK_IN_SYNC`, and `DEHYDRATE` for a foreign
revision), a rename followed by `CfSetInSyncState` (a rename clears the flag even for the
provider's own process), or a removal. It leaves alone a file out of sync (a local edit not
uploaded yet), an item that is no placeholder of ours, and a file open for writing elsewhere; the
event is offered again at the next poll.

## 8. Pins

`pin.rs` decides: an item whose own state is `Inherit` or `Unspecified` takes its folder's, up to
the root. A pinned file missing bytes is hydrated, an unpinned file in sync is dehydrated, and a
file out of sync is never dehydrated, because its bytes are the only copy.

`pinning.rs` acts: it reads the state with `CfGetPlaceholderInfo(STANDARD)`, and calls
`CfHydratePlaceholder` or `CfDehydratePlaceholder`. A pinned folder applies its state to what it
holds; a pinned folder Windows never listed is populated first, so every file in it is kept.
`Pins::set`, which `pdfs-host pin` uses, sets the state with `CfSetPinState` (recursively for a
folder) and applies it. The follower applies pins to what it creates or refreshes.

## 9. A restart

With full population, Windows lists a folder once and never again, so a new host process would
start with an empty tree and know none of the placeholders on disk. Each listing therefore
records its folder as listed in the store, and `Provider::restore` puts every listed folder back
into the tree from the store, before the root is connected. It reads only the store, so a host
that starts offline still knows its placeholders.

The watch hears nothing while the host is off. So once the root is connected, the watch reads every
listed folder on disk and `scan::plan` compares it with the tree. The same happens when
`ReadDirectoryChangesW` reports that records were lost.

| On disk | What happens |
|---|---|
| No placeholder, or a file placeholder out of sync | Settled as a change the watch reported |
| A placeholder in another place than in the tree | Renamed on Drive |
| Missing | Put back as an online-only placeholder |

Windows announces a rename before it does it, so for a moment the disk has the old name and the tree the
new one. Renames announced in the last 10 seconds before a comparison, or during it, are therefore not
judged; the comparison runs again 15 seconds later.

Nothing is trashed on Drive because it is missing on disk: a folder that was moved away or lost
would take the whole Drive with it.

A difference can also come from Drive: the host may end after a change is in the tree and before it
is on disk. The follower therefore sets a mark in the store while it applies changes. A start that
finds the mark moves the item on disk instead of renaming it on Drive. The follower does not begin
before the first comparison is through.

## 10. The host process

`pdfs-host run`, and the `service` thread of `pdfs-hostw.exe`, start in this order:

1. The stop signal: a named event `Local\io.narl.<app dir>.host.stop`, made first, so a `stop`
   sent during the start is not lost. The single-instance mutex
   `Local\io.narl.<app dir>.host` was claimed before.
2. The store (`cache.db`) and the content cache.
3. The session from Credential Manager (`auth::resume_client`), and My files, from Drive or, when
   Drive cannot be reached, from the store.
4. `Provider::restore` ([§9](#9-a-restart)).
5. The sync root's registration, again at every start (`CF_REGISTER_FLAG_UPDATE` for one
   registered before), and its path in `sync-root.txt`.
6. `DriveHost` with 4 drain workers, and the link probe.
7. The Cloud Files connection, with the watch.
8. The control pipe.
9. `Remote` and `Follow`.

Its threads:

| Thread | What it does |
|---|---|
| Cloud Files callbacks | Windows' own threads, which call into `syncroot` |
| `watch` | Reads change records; a settler thread settles quiet paths |
| `follow` | Polls Drive's changes every 15 s |
| drain workers (4) | Upload the queue |
| `link` | Reads the root every 60 s while Drive answers, every 10 s while it does not, tells a lost link from an ended session, and sets the link state for the queue and for reads |
| `control` | Takes pipe clients, one thread each |
| `stop` | Waits on the stop event |
| tokio runtime | Runs the Drive calls; the threads above block on it |

It stops on Ctrl+C or the stop event: the pipe, the follower and the connection go first, the
drain gets 20 seconds for what is queued, and the session's refreshed tokens are saved. When Windows
ends the session it gets one second, and while paused or offline none: the queue is on disk.

`run::run` returns why it ended (`End`), and `service` goes on from there: a sign-in starts it again
on the new session, a sign-out waits for the next sign-in, and a start that failed is tried again
after a minute. The icon reads the same `Status` answer the control pipe gives.

The store keeps the uid of My files. When Drive gives another one, a different account has signed in,
and the start is refused (`OtherAccount`): the earlier folder would otherwise be read as changes to
the new account's Drive. `run::reset` sets the folder and the store aside.

The windows are plain Win32, from templates built in memory, so they need no graphics driver and work
with a screen reader. `build.rs` compiles the icon, the version and the manifest (current controls,
per-monitor scaling) into both programs.

## 11. The control pipe

`pdfs-core`'s control protocol, one JSON line each way, over the named pipe
`\\.\pipe\io.narl.<app dir>.<USERNAME>` in place of the Unix socket. `control::send` reaches it
on Windows. The host itself answers `Status`, `Pin`, `Unpin`, `ListPins` and `SetSyncPaused`. `services` answers
the requests for the trash, versions, sharing and search, with the services of `pdfs-vfs` the Linux
daemon uses. Every other request gets an error. A path is resolved through the identity in its
placeholder, so a file is found by what it is on Drive, not by its name. See the [security model](SECURITY_MODEL.md#who-can-use-the-client) for who
can connect.

## 12. Names

`pdfs_vfs::names` decides every Windows name, and nothing else does. A name Windows cannot hold
is escaped reversibly, as rclone does: `<>:"/\|?*` become their full-width forms, a trailing dot
or space and the control characters get look-alikes, a device name gets a leading `‛`, and within
a case-only group all but one item get a tag from their uid. An item whose name is too long even
then is left out of the listing, with a warning in the log. A local name is mapped back to its
uid through the listing, so an edit or delete through it reaches that node and no other.

## 13. What Windows does differently

The findings collected while building this are in
[`docs/WINDOWS.md` → Findings](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md#findings-so-far).
The ones that shape the code here:

- No callback for the provider's own I/O, so the tests list and copy through a child `cmd`.
- No report of a write or a new item, hence the watch.
- Change records name paths as the folder was opened (`RUNNER~1`), so the watch joins them to
  the canonical root.
- A rename clears the in-sync state even for the provider's own process.
- Some POSIX errors have no Win32 equivalent: `mkdir` below a file gives
  `ERROR_PATH_NOT_FOUND`, a folder moved into itself and `DeleteFile` on a folder give
  `ERROR_ACCESS_DENIED`.
