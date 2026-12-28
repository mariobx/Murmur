# Murmur desktop

## Install and connect

Choose a [release](https://github.com/mariobx/Murmur/releases) or open a successful [Desktop packages workflow](https://github.com/mariobx/Murmur/actions/workflows/desktop.yml) and download the artifact for your computer. A workflow artifact requires a GitHub login. Unzip it and keep each checksum beside its package. Each package includes the application, local daemon and license.

| Computer | Package | Launch | Verify the download |
| --- | --- | --- | --- |
| Windows x64 | `Windows-x86_64.exe` installer | Close any running copy, install and open **Murmur** from Start. The console CLI is `bin\murmur.exe` under the installation folder. | Run `Get-FileHash .\Murmur-*.exe` in PowerShell and compare the SHA-256 value with the adjacent file. |
| Apple Silicon | `macOS-arm64.dmg` | Open the disk image and drag **Murmur** to Applications. Eject the disk image before launching the app. | Run `shasum -a 256 -c *.sha256`. |
| Intel Mac | `macOS-x86_64.dmg` | Use the same Applications folder installation. | Run `shasum -a 256 -c *.sha256`. |
| Linux x86_64 | `Linux-x86_64.deb` or `.tar.gz` | On Ubuntu 24.04 use `sudo apt install ./Murmur-*.deb` and open Murmur from the application menu. For a portable installation on a compatible distribution, extract the archive and run `bin/murmur`. Keep both programs together. | Run `sha256sum -c *.sha256` with both packages present. |

Artifacts are for testing. Checksums detect damaged downloads. Windows installers lack an Authenticode signature. macOS has a local ad-hoc signature and has not been notarized by Apple. Operating system policy may block these builds. For public distribution, follow [Apple's notarization process](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution) and [Microsoft's packaging guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/packaging/).

Murmur reuses a local gateway that is already listening. Otherwise it starts the adjacent `murmurd` and stops that child on normal exit. If you run an independent service, upgrade and restart that service separately. Linux users can keep the [optional systemd service](../contrib/murmurd.service) for a user installation under `~/.local/bin`.

1. Open **Connect**. Choose an agent, review its proposed changes and approve the connections you want. For manual Streamable HTTP MCP configuration, the default URL is `http://127.0.0.1:11435/mcp`.
2. In **Providers**, add the services and local engines you want to use. Install and sign in to any vendor CLI or ACP adapter separately.
3. Open **Swarm** and run a request from your connected agent. Review hooks in the agent's own client where required.

### Platform limits

- Windows live attachment to an existing Codex conversation needs a separate transport. The current integration uses a Unix socket. Installed ACP adapters determine what chats can be started or resumed. See [vendor compatibility](vendor-compatibility.md).
- Shell jobs and hooks written for `sh` need a POSIX shell and the commands in the hook on the agent's PATH. Native Windows installations may lack them. Windows detects native CLI executables. Script wrappers may need separate setup.
- A Mac launched from Finder does not run shell profiles. Murmur includes standard Homebrew, Cargo, npm and local binary directories in the gateway's search path.
- Systemd sleep inhibition and Linux-specific hardware sensors are Linux features. Rust Glass uses Vulkan on Linux, Metal on macOS and DirectX 12 or Vulkan on Windows.

## Build a package locally

Use a current stable Rust toolchain, [CMake and CPack](https://cmake.org/cmake/help/latest/module/CPack.html) 3.24 or newer, and Ninja. Use the native host for each package. Install NSIS on Windows, Xcode Command Line Tools on macOS, or Debian packaging tools and the desktop libraries listed in the workflow on Ubuntu.

From the repository root, build the desktop and daemon on Linux or macOS.

```sh
cargo build --release --locked --bin murmur --bin murmurd
```

For Windows, include the small launcher that keeps a console window from opening with the GUI.

```powershell
cargo build --release --locked --features murmur-gui/windows-launcher --bin murmur --bin murmurd --bin murmur-desktop
```

Package on the same machine.

```sh
cmake -G Ninja -S packaging -B target/desktop
cpack --config target/desktop/CPackConfig.cmake -C Release
```

CPack writes packages under `target/desktop/artifacts`. If Cargo uses a custom target directory, add `-DMURMUR_BIN_DIR=/absolute/path/to/release` to the CMake command.

The workflow installs or extracts the result into a path containing spaces. It checks the two versions, starts a temporary loopback daemon and calls it using the packaged CLI. These checks run without a graphical session. Before publishing, open the application on each platform, confirm that the wizard appears on a fresh profile and check a second launch with a pre-existing daemon.

A push to main, a desktop branch build, a relevant pull request or a manual run builds test artifacts. Only a version tag matching the Cargo workspace version (for example `v0.1.0`) can create a draft GitHub release. All four builds must pass first. Review the packages and signing status before publishing.
