# Security Policy

## Supported versions

There is no release yet. Fixes land on `main`; please reproduce with an installer from the latest
CI run before reporting.

For what the client protects and what it does not, written for users, see the
[security model](docs/SECURITY_MODEL.md).

## Reporting a vulnerability

**Do not open a public issue.** Report privately through GitHub's
[private vulnerability reporting](https://github.com/narrrl/proton-drive-windows/security/advisories/new),
or by email to <contact@narl.io>.

Please include your Windows version, the installer's version, what an attacker gains, and a
reproduction if you have one. You can expect an acknowledgement within a few days, and you are
credited in the advisory unless you ask otherwise.

A vulnerability in the shared crates (`pdfs-core`, `pdfs-store`, `pdfs-drive`, `pdfs-vfs`) affects
the Linux client too; report it to
[proton-drive-linux](https://github.com/narrrl/proton-drive-linux/security/advisories/new), or
here, and it will be moved.

## Scope

The interesting boundaries are:

- **Credentials.** The session and key passphrases live in Windows Credential Manager. Anything
  that writes them elsewhere (the log, temp files, crash dumps) is a vulnerability.
- **The control pipe.** Anything that can send requests on the host's pipe uses your
  authenticated session. It refuses remote clients, is created first by the host, and keeps
  Windows' default pipe security. A way for another user, or a remote machine, to reach it is in
  scope.
- **The sync root and the cache.** Decrypted content in the Proton Drive folder and in
  `%LOCALAPPDATA%`. A way to make the client write it where your user's permissions do not
  protect it is in scope.
- **The installer.** Anything that makes it run code from a place another user can write, or
  change another user's setup.
- **Cryptography.** Key derivation, signature handling, and anything that could publish plaintext
  or the wrong key material to Proton.

Out of scope: vulnerabilities in Proton's own service (report those to Proton AG), and issues that
need an attacker who already runs code as your user.
