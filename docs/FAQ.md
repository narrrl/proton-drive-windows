# FAQ

**Is this an official Proton app?**
No. It is a community client, not affiliated with or endorsed by Proton AG. Proton's own Windows
app is at [proton.me/drive/download](https://proton.me/drive/download).

**How is it different from Proton's Windows app?**
It is built on the same Windows API as OneDrive (Cloud Files), so files are placeholders that
download when opened. It shares its core with [Proton Drive for
Linux](https://github.com/narrrl/proton-drive-linux), and it is open source under MIT. It has no
desktop app yet: no Photos, sharing or backup of other folders.

**Can I use it next to Proton's app?**
Yes, as long as each has its own folder. Both upload what you change in their folder.

**Are my files encrypted?**
Yes. Files and names are encrypted with your Proton keys before they leave the computer, as in
Proton's own apps. On this computer, downloaded files are plain files in the folder. See the
[security model](SECURITY_MODEL.md).

**Why is it not in Explorer's navigation pane?**
Windows shows a cloud provider there only for an app with package identity, which needs a signed
package. Until there is one, pin `%USERPROFILE%\Proton Drive` to Quick access.

**Why does SmartScreen warn about the installer?**
The installer is not signed yet. Signing needs a code-signing certificate.

**Does it need administrator rights?**
No. It installs and runs per user.

**How much disk space does it use?**
Downloaded files take their own size in the folder, like any file. Free up space on what you do
not need offline. Besides that, the block cache takes up to 5 GiB by default
(`cache_budget`, see [Configuration](CONFIGURATION.md#configjson)), and the local database a few
MB per thousand items.

**What happens to a change made while offline?**
It is queued on disk and uploaded when Drive can be reached again, also after a restart.

**What happens to a change made while the host is not running?**
Edits, new files and folders, renames and moves are found and uploaded at the next start. A file
deleted meanwhile comes back as an online-only file, because a folder that is missing for another
reason must never empty your Drive. Delete it again while the host runs.

**What if a file is changed here and on another device at the same time?**
The upload checks which revision the file was made from. If Drive has a newer one, the local
edit is kept as a conflict copy next to it, and nothing is overwritten.

**Why does a file show a different name than on the web?**
Windows cannot hold some names Drive allows: `<>:"/\|?*`, device names such as `CON`, a trailing
dot or space, and two names that differ only in case. Those are shown with a reversible escape,
the one rclone uses: `a?.txt` is `a？.txt`, `CON.txt` is `‛CON.txt`. Renaming in the folder writes
the real name back to Drive.

**Can I sign in with another account later?**
Yes. The folder stays with the account that first used it, so its files never mix with another
account's. After signing in with another one, choose **Use this account here** in the icon's menu: the
earlier folder is renamed and kept, and a new one is made.

**Does it work with a self-hosted server?**
Not this program: it signs in to Proton only. An installer for
[Axion](https://github.com/narrrl/axion) is planned.
