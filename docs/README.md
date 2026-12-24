# Proton Drive for Windows documentation

Proton Drive for Windows is an unofficial Proton Drive client for Windows. My files appears in
Explorer as a folder whose files download when you open them. They can be kept on the device or
freed again, and they upload when you change them. It shares its core with
[Proton Drive for Linux](https://github.com/narrrl/proton-drive-linux).

The client is a **preview**: see the status note in the [README](../README.md).

## Where to start

- **New here?** [Getting started](GETTING_STARTED.md) takes you from installing to your first
  pinned folder.
- **Installing, updating or removing it?** [Installation](INSTALL.md).
- **Something not working?** [Troubleshooting](TROUBLESHOOTING.md) starts with the log.
- **Quick question?** Try the [FAQ](FAQ.md).

## Reference

| Page | What it covers |
|---|---|
| [Command-line reference](CLI.md) | Every `pdfs-host` command |
| [Configuration](CONFIGURATION.md) | `config.json`, file locations, environment variables, start at sign-in |
| [Security model](SECURITY_MODEL.md) | What protects your files, what is kept on this computer, what can reach the host |
| [Changelog](CHANGELOG.md) | What changed |

## Contributing

| Page | What it covers |
|---|---|
| [Development guide](DEVELOPMENT.md) | Building and running from source, working on the shared crates, building the installer |
| [Architecture](ARCHITECTURE.md) | The crates, how Cloud Files maps onto the shared services, the host's threads, the control pipe |
| [Testing](TESTING.md) | Unit tests, the Windows integration tests and the installer check |
| [Roadmap](ROADMAP.md) | What is left before the first release, and after it |
| [The Windows plan](https://github.com/narrrl/proton-drive-linux/blob/main/docs/WINDOWS.md) | The steps, what is done, and what Windows turned out to do differently |

Also see [CONTRIBUTING.md](../CONTRIBUTING.md), and [SECURITY.md](../SECURITY.md) to report a
vulnerability privately.
