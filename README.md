<h1 align="center"><img src="assets/findwiz.svg" width="48" height="48" alt=""><br>FindWiz</h1>
<p align="center"><strong>Find that file.</strong></p>
<p align="center">Indexed filename search for Windows, macOS, and Linux. Choose the drives and folders to index, then look up a file from your desktop or terminal.</p>
<p align="center">
  <a href="https://github.com/Linkek/FindWiz/releases/latest"><strong>Download FindWiz</strong></a>
  · <a href="https://linkek.github.io/FindWiz/">Try the search demo</a>
  · <a href="#command-line">Command line</a>
</p>
<p align="center"><img src="site/assets/social-card.png" width="720" alt="FindWiz filename search with an illustrative results list."></p>

## Install

Each package includes the desktop app and the [command-line tool](#command-line).

| System | Install | Portable |
| --- | --- | --- |
| Windows x64 | [Setup EXE](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-windows-x64-setup.exe) | [ZIP](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-windows-x64-portable.zip) |
| macOS with Apple Silicon | [Universal DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-universal.dmg) · [Apple Silicon DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-apple-silicon.dmg) | [Apple Silicon tar archive](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-apple-silicon.tar.gz) |
| macOS with Intel | [Universal DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-universal.dmg) · [Intel DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-intel.dmg) | [Intel tar archive](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-intel.tar.gz) |
| Linux x64 | [DEB](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.deb) · [RPM](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.rpm) | [Tar archive](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.tar.gz) |

- **Windows.** Run the setup EXE or extract the ZIP and open `findwiz.exe`.
- **macOS.** Open a DMG and drag FindWiz into Applications, or extract the tar archive and open `FindWiz.app`.
- **Linux.** Install the download with `sudo apt install ./findwiz-linux-x64.deb` on Debian-based systems or `sudo dnf install ./findwiz-linux-x64.rpm` on Fedora. From the extracted tar archive, run `./findwiz`.

### Scripted installation

Download the script for your system and compare its hash with the release manifest before running it. The scripts use the latest release by default and verify the downloaded package.

| System | Script | Run after downloading |
| --- | --- | --- |
| Windows x64 | [install.ps1](https://github.com/Linkek/FindWiz/releases/latest/download/install.ps1) | `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1` |
| macOS and Linux | [install.sh](https://github.com/Linkek/FindWiz/releases/latest/download/install.sh) | `sh ./install.sh` |

To select a release, pass `-Version v0.2.1` on Windows or `--version v0.2.1` on macOS and Linux. On Windows, pass `-Interactive` to show the setup wizard.

On Linux, the shell installer adds a desktop launcher and installs both executables in `~/.local/bin`. On macOS, it installs the app in `~/Applications` and links the CLI in `~/.local/bin`.

### Release notes and verification

Compare the downloaded file’s SHA-256 hash with the entry for that filename in the manifest. Use `Get-FileHash` in PowerShell, `shasum -a 256` on macOS, or `sha256sum` on Linux. [Release notes](https://github.com/Linkek/FindWiz/releases/latest) · [SHA-256 manifest](https://github.com/Linkek/FindWiz/releases/latest/download/SHA256SUMS) · [Build from source](#build-from-source)

<details>
<summary>Platform requirements and signing</summary>

- **Windows.** Setup installs for the current user, adds a Start menu shortcut, and puts the CLI on the user’s `PATH`. The Windows executables are unsigned, so SmartScreen may show a prompt.
- **Linux.** The x64 packages are built on Ubuntu 22.04. Install the DEB or RPM package for GNOME Activities search.
- **macOS.** FindWiz requires macOS 12 or later. The app bundles are ad-hoc signed and ship without Apple notarization. For a Gatekeeper prompt, see [Apple’s instructions for opening an app from an unidentified developer](https://support.apple.com/en-us/102445).

</details>

## Search your files

1. **Choose where to search.** On first launch, select one or more local or network drives. You can also use **Suggested folders**, **Browse…**, or enter an absolute folder path and choose **Add**. On Windows you can enter a UNC share such as `\\NAS\Documents`. On macOS or Linux, connect to the share in your operating system and choose its mounted directory.
2. **Start indexing and search.** Choose **Start indexing**, then enter part of a filename or folder name. Search is case-insensitive. Results appear as entries are indexed. The footer shows the entry, folder, and skip counts and the location being scanned.
3. **Manage your sources.** Open **Settings** and use **Search sources** to change what FindWiz indexes, then choose **Save sources**. Use **Rebuild index** to rescan your saved sources. To start over, remove all sources and choose **Clear index**.

The desktop app and CLI share a local index for your account. FindWiz records names and file locations without opening file contents. Saved sources load automatically when FindWiz opens. The indexer watches for changes while it runs and refreshes sources periodically when it cannot watch them. A rebuild keeps the existing results available while the new index is prepared.

If a drive or share is offline, click the offline count in the footer to see which sources to reconnect. On macOS and Linux, enable **Keep the index updated after I sign in** in **Settings** to start indexing in the background when you sign in.

### Choose where to store the index

Under **Index storage** on the first-run screen or in **Settings**, choose **Choose index folder…**. Pick a writable local folder where you want FindWiz to keep the database. Choose **Start indexing** on first run or **Save storage** in Settings. If you also changed your search sources, choose **Save changes**. **Use default** selects the original per-user location.

If you already have an index, FindWiz compacts it and verifies the new copy before switching to it. Your selected search sources carry over. The desktop app, background indexer, and CLI share the active index. FindWiz creates a `.findwiz-index` subfolder in a custom location. **Index storage** shows your selection and the space used by the index when available.

If FindWiz cannot remove the previous index after a move, `findwiz-cli storage show` includes the path to the retained copy.

### Quick search on Windows

Press **Ctrl+Shift+K** or click the FindWiz icon in the Windows notification area. Type to search, use the arrow keys to select a result, and press **Enter** to open it. Press **Esc** or switch to another window to dismiss quick search.

In **Settings** under **Global shortcut**, choose **Change shortcut**, type a combination such as `Ctrl+Alt+K`, and choose **Save shortcut**. If the combination is in use, FindWiz keeps the previous shortcut. Choose **Reset shortcut** to restore the default.

Choose **Open FindWiz** in quick search or from the notification-area icon’s right-click menu to show the full window. Closing that window leaves FindWiz running in the notification area. Choose **Quit FindWiz** from the icon’s menu to exit. Enable **Start FindWiz when I sign in** in **Settings** to start FindWiz in the notification area after you sign in to Windows.

### Search from your desktop launcher

**Windows.** The installer registers a Start menu shortcut you can find with **Win+S**. To make an existing local folder eligible for taskbar file results, explicitly include it in Windows Search. Windows maintains that index and controls when those results appear. [Windows Search setup and permissions](docs/windows-search.md)

**GNOME.** Install the DEB or RPM package and build your FindWiz index. Open Activities with the Super key and type part of a filename. FindWiz searches the existing index for that phrase, ignoring case. If FindWiz doesn’t appear in results, check **Settings → Search** and enable FindWiz. Sign out and back in if GNOME needs to reload the provider.

## Command line

Use `findwiz-cli` from your terminal. If you have a portable download, run it from the extracted directory or add that directory to your `PATH`. On macOS, the CLI is in `FindWiz.app/Contents/MacOS/`. The shell installer adds command links under `~/.local/bin`. On Windows, open a new terminal after installing to pick up the installer’s `PATH` change.

```sh
findwiz-cli index "$HOME/Documents" "$HOME/Pictures"
findwiz-cli search "project brief"
findwiz-cli --json search "report"
findwiz-cli status
```

| Command | Action |
| --- | --- |
| `index <folder> [more folders…]` | Save the folders to search and build the index. |
| `search <query> [--limit N]` | Print up to 100 matching paths by default. Put `--json` before `search` for structured output. |
| `roots` or `roots suggested` | Show the current folders or suggested folders. |
| `status` | Report the current index state. |
| `storage show` | Show the active index folder and database path. |
| `storage move <folder>` | Move the index to a local folder. Quote paths that contain spaces. |
| `storage move --default` | Move the index back to the default per-user location. |
| `rebuild` | Refresh the index using saved folders. |
| `background` | Watch folders and update the index in the current terminal. |
| `startup status`, `startup enable`, `startup disable` | Check or change whether the indexer starts when you sign in. |

On Windows, `findwiz-cli windows-search status <folder>` checks whether a folder is in the Windows Search index scope. Use `findwiz-cli windows-search include <folder>` to request inclusion.

## Build from source

Install the current [stable Rust toolchain](https://rustup.rs/). On Windows, use the MSVC Rust toolchain and Visual Studio C++ Build Tools. On macOS, install the Xcode Command Line Tools. On Ubuntu, follow the **Install Linux build and smoke-test dependencies** step in the [build workflow](.github/workflows/native-release.yml).

```sh
git clone https://github.com/Linkek/FindWiz.git
cd FindWiz
cargo build --locked --release --bin findwiz --bin findwiz-cli
cargo build --locked --release --no-default-features --bin findwiz-cli
```

The second command builds the CLI on its own. Binaries are written to `target/release` by default.

<a name="spacewiz"></a>

## Companion app

FindWiz is a companion to [SpaceWiz](https://linkek.github.io/SpaceWiz/), the visual disk space analyzer for finding what takes up storage.

## License

The [FindWiz License 1.0](LICENSE) permits personal and business use, modification, and free redistribution under the same terms with the original notices. It prohibits selling the software and its forks. Third-party components retain their own licenses.
