# Getting started

This page takes you from installing to a folder you keep on the device. It assumes Windows 10
(version 1809 or newer) or Windows 11, and a Proton account.

> [!WARNING]
> The client is a preview. Try it with data you have another copy of.

## 1. Install

Run the installer as described in [Installation](INSTALL.md#the-installer). It needs no
administrator rights. At the end, the sign-in window opens.

## 2. Sign in

Enter your Proton email and password. The window then asks for what your account needs:

- the 2FA code, only if your account has two-factor authentication;
- the mailbox password, only if your account has one;
- a CAPTCHA, only if Proton asks for one (common on a VPN). It opens in your browser. Solve it
  there, and choose **OK** in the window.

The session is stored in Windows Credential Manager. When the sign-in is done, your folder opens. The
host runs in the background from now on, and starts again every time you sign in to Windows.

To sign in later, open **Proton Drive** from the Start menu. `pdfs-host login` does the same in a
terminal.

### The icon in the notification area

The icon next to the clock shows how things stand. Windows hides new icons at first: click the arrow
there, and drag the icon out to keep it in view.

| It shows | Meaning |
|---|---|
| Up to date | Everything is on Drive |
| Uploading | Changes are on their way |
| Paused | Changes wait until you choose **Resume** |
| Offline | Drive cannot be reached. Changes wait |
| Attention | A change keeps failing, or the folder is not available. Click it for the reason |
| Sign in | Nobody is signed in, or Proton ended the session |

A click opens the folder. A right-click opens the menu, with **Recent activity**, **View the trash**,
pause, sign-out, **Settings**, the log and **Quit**. The [settings](CONFIGURATION.md#the-settings-window) hold the size of
the cache, limits for uploads and downloads, and whether the app tells you about new versions.

## 3. Open your files

Choose **Proton Drive** in Explorer's navigation pane, or open `%USERPROFILE%\Proton Drive`. It
lists My files.
Explorer's status column shows each item's state:

| Icon | Meaning |
|---|---|
| Blue cloud | Online only: nothing is downloaded. Opening it downloads it |
| Green tick in a white circle | Downloaded, and kept until space is needed or you free it |
| White tick in a green circle | Always kept on this device |
| Two blue arrows | Being uploaded or downloaded |

Open a file as you would any other. The first open of a large file takes as long as the part a
program reads. A video starts playing before all of it is downloaded.

## 4. Keep a folder on this device

Right-click a file or a folder and choose **Always keep on this device**. Everything in it is
downloaded, including what Drive has in folders you never opened, and it stays readable offline.
**Free up space** drops the downloaded bytes again; the files stay listed and download again when
opened.

The same from a terminal, in the folder:

```powershell
cd "$env:USERPROFILE\Proton Drive"
& "$env:LOCALAPPDATA\Programs\Proton Drive (pdfs)\pdfs-host.exe" pin Documents
```

## 5. Change things

Make, edit, rename, move and delete files in the folder as usual. Each change is queued on disk
first and uploaded in the background. `pdfs-host status` shows how many are waiting. A change made
on another device shows in the folder within about 15 seconds.

What you delete goes to the trash of Proton Drive. **View the trash** in the icon's menu lists it,
restores it or deletes it for good.

Some changes are refused, with an error from Explorer:

- deleting a folder that still has items in it. Explorer deletes the items first, so this
  shows only when one of them could not be deleted;
- changing an item shared with you without the right to edit it;
- renaming onto a name that is taken.

## Next

- [Command-line reference](CLI.md): every command.
- [Configuration](CONFIGURATION.md): the cache size, another folder, where files are kept.
- [Troubleshooting](TROUBLESHOOTING.md): when something does not work.
