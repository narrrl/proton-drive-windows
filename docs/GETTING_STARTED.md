# Getting started

This page takes you from installing to a folder you keep on the device. It assumes Windows 10
(version 1809 or newer) or Windows 11, and a Proton account.

> [!WARNING]
> The client is a preview. Try it with data you have another copy of.

## 1. Install

Install `pdfs-host.msi` as described in [Installation](INSTALL.md#the-installer). It needs no
administrator rights. Nothing starts yet, because nobody has signed in.

## 2. Sign in

Open **Proton Drive sign-in** from the Start menu. A console window asks for:

- your Proton email and password;
- the 2FA code, only if your account has two-factor authentication;
- the mailbox password, only if your account has one;
- a CAPTCHA, only if Proton asks for one (common on a VPN). The console prints a link. Open it
  in your browser, solve the CAPTCHA, and press Enter in the console.

The session is stored in Windows Credential Manager. When the sign-in is done, the host starts in
the background, and it starts again every time you sign in to Windows.

## 3. Open your files

Open `%USERPROFILE%\Proton Drive` in Explorer (type it in the address bar). It lists My files.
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

Some changes are refused, with an error from Explorer:

- deleting a folder that still has items in it. Explorer deletes the items first, so this
  shows only when one of them could not be deleted;
- changing an item shared with you without the right to edit it;
- renaming onto a name that is taken.

## Next

- [Command-line reference](CLI.md): every command.
- [Configuration](CONFIGURATION.md): the cache size, another folder, where files are kept.
- [Troubleshooting](TROUBLESHOOTING.md): when something does not work.
