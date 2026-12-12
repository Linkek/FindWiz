<h1 align="center"><img src="assets/findwiz.svg" width="48" height="48" alt=""><br>FindWiz</h1>
<p align="center"><strong>You named it something. FindWiz remembers what.</strong></p>
<p align="center">Indexed filename search for Windows, macOS, and Linux. Pick the drives and folders to index, type a few letters, and there it is, from your desktop or from your terminal with <code>fwz</code>.</p>
<p align="center">
  <a href="https://github.com/Linkek/FindWiz/releases/latest"><strong>Download FindWiz</strong></a>
  · <a href="https://linkek.github.io/FindWiz/">Try the search demo</a>
  · <a href="#command-line">Command line</a>
  · <a href="#the-wiz-family">The Wiz family</a>
</p>
<p align="center"><img src="site/assets/social-card.png" width="720" alt="FindWiz filename search with an illustrative results list."></p>

`final_v2_REALLY_final.docx`? `IMG_4032.jpg`? That one spreadsheet that’s *somewhere* on the NAS? FindWiz builds a local index of the file and folder names you care about, so search answers right away instead of crawling your disk every time you ask. It only reads names and locations. Your file contents stay unopened.

## Install

Every package has the desktop app and the [command-line tool](#command-line). Pick your system and go.

| System | Install | Portable |
| --- | --- | --- |
| Windows x64 | [Setup EXE](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-windows-x64-setup.exe) | [ZIP](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-windows-x64-portable.zip) |
| macOS with Apple Silicon | [Universal DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-universal.dmg) · [Apple Silicon DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-apple-silicon.dmg) | [Apple Silicon tar archive](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-apple-silicon.tar.gz) |
| macOS with Intel | [Universal DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-universal.dmg) · [Intel DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-intel.dmg) | [Intel tar archive](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-intel.tar.gz) |
| Linux x64 | [DEB](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.deb) · [RPM](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.rpm) | [Tar archive](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.tar.gz) |

- **Windows.** Run the setup EXE, or extract the ZIP and open `findwiz.exe`.
- **macOS.** Open a DMG and drag FindWiz into Applications, or extract the tar archive and open `FindWiz.app`.
- **Linux.** Run `sudo apt install ./findwiz-linux-x64.deb` on Debian-based systems or `sudo dnf install ./findwiz-linux-x64.rpm` on Fedora. From the extracted tar archive, run `./findwiz`.

### Scripted installation

Prefer a one-liner? Download the script for your system and compare its hash with the release manifest before you run it. The scripts install the latest release by default and check the package they download against the same manifest.

| System | Script | Run after downloading |
| --- | --- | --- |
| Windows x64 | [install.ps1](https://github.com/Linkek/FindWiz/releases/latest/download/install.ps1) | `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1` |
| macOS and Linux | [install.sh](https://github.com/Linkek/FindWiz/releases/latest/download/install.sh) | `sh ./install.sh` |

To pick a specific release, pass `-Version v0.2.1` on Windows or `--version v0.2.1` on macOS and Linux. On Windows, pass `-Interactive` to see the setup wizard.

On Linux, the shell installer adds a desktop launcher and puts the executables in `~/.local/bin`. On macOS, it installs the app in `~/Applications` and links the command-line tool into `~/.local/bin`.

### Release notes and verification

Trust, but verify: compare the downloaded file’s SHA-256 hash with the entry for that filename in the manifest. Use `Get-FileHash` in PowerShell, `shasum -a 256` on macOS, or `sha256sum` on Linux. [Release notes](https://github.com/Linkek/FindWiz/releases/latest) · [SHA-256 manifest](https://github.com/Linkek/FindWiz/releases/latest/download/SHA256SUMS) · [Build from source](#build-from-source)

<details>
<summary>Platform requirements and signing</summary>

- **Windows.** Setup installs for the current user, adds a Start menu shortcut, and puts the command-line tool on the user’s `PATH`. The Windows executables are unsigned, so SmartScreen may show a prompt.
- **Linux.** The x64 packages are built on Ubuntu 22.04. Install the DEB or RPM package for GNOME Activities search.
- **macOS.** FindWiz requires macOS 12 or later. The app bundles are ad-hoc signed and ship without Apple notarization. For a Gatekeeper prompt, see [Apple’s instructions for opening an app from an unidentified developer](https://support.apple.com/en-us/102445).

</details>

## Search your files

1. **Choose where to search.** On first launch, select one or more local or network drives. You can also use **Suggested folders**, **Browse…**, or enter an absolute folder path and choose **Add**. On Windows you can enter a UNC share such as `\\NAS\Documents`. On macOS or Linux, connect to the share in your operating system and choose its mounted directory.
2. **Start indexing and search.** Choose **Start indexing**, then type part of a filename or folder name. Search ignores case, and results appear while entries are still being indexed. The footer shows the entry, folder, and skip counts and the location being scanned.
3. **Manage your sources.** Open **Settings** and use **Search sources** to change what FindWiz indexes, then choose **Save sources**. Use **Rebuild index** to rescan your saved sources. To start over, remove all sources and choose **Clear index**.

The desktop app and the command line share one local index for your account. FindWiz records names and file locations without opening file contents. Saved sources load automatically when FindWiz opens. The indexer watches for changes while it runs and refreshes sources periodically when it cannot watch them. A rebuild keeps the existing results available while the new index is prepared.

If a drive or share is offline, click the offline count in the footer to see which sources to reconnect. On macOS and Linux, enable **Keep the index updated after I sign in** in **Settings** to start indexing in the background when you sign in.

### Choose where to store the index

Under **Index storage** on the first-run screen or in **Settings**, choose **Choose index folder…**. Pick a writable local folder where you want FindWiz to keep the database. Choose **Start indexing** on first run or **Save storage** in Settings. If you also changed your search sources, choose **Save changes**. **Use default** selects the original per-user location.

If you already have an index, FindWiz compacts it and verifies the new copy before switching to it. Your selected search sources carry over. The desktop app, background indexer, and command line share the active index. FindWiz creates a `.findwiz-index` subfolder in a custom location. **Index storage** shows your selection and the space used by the index when available.

If FindWiz cannot remove the previous index after a move, `fwz storage show` (or `findwiz-cli storage show`) includes the path to the retained copy.

### Quick search on Windows

Press **Ctrl+Shift+K** or click the FindWiz icon in the Windows notification area. Type to search, use the arrow keys to select a result, and press **Enter** to open it. Press **Esc** or switch to another window to dismiss quick search.

In **Settings** under **Global shortcut**, choose **Change shortcut**, type a combination such as `Ctrl+Alt+K`, and choose **Save shortcut**. If the combination is in use, FindWiz keeps the previous shortcut. Choose **Reset shortcut** to restore the default.

Choose **Open FindWiz** in quick search or from the notification-area icon’s right-click menu to show the full window. Closing that window leaves FindWiz running in the notification area. Choose **Quit FindWiz** from the icon’s menu to exit. Enable **Start FindWiz when I sign in** in **Settings** to start FindWiz in the notification area after you sign in to Windows.

### Search from your desktop launcher

**Windows.** The installer registers a Start menu shortcut you can find with **Win+S**. To make an existing local folder eligible for taskbar file results, explicitly include it in Windows Search. Windows maintains that index and controls when those results appear. [Windows Search setup and permissions](docs/windows-search.md)

**GNOME.** Install the DEB or RPM package and build your FindWiz index. Open Activities with the Super key and type part of a filename. FindWiz searches the existing index for that phrase, ignoring case. If FindWiz doesn’t appear in results, check **Settings → Search** and enable FindWiz. Sign out and back in if GNOME needs to reload the provider.

## Command line

The command line goes by two names: **`findwiz-cli`** and the Wiz family shortcut **`fwz`**. They’re the same tool with the same options and the same index, so pick whichever is easier to type. `fwz` ships with releases after v0.2.1. Older releases only have `findwiz-cli`.

```sh
fwz index "$HOME/Documents" "$HOME/Pictures"
fwz search "project brief"
fwz --json search "report"
fwz status
```

**Where to find it.** The Windows setup, the DEB and RPM packages, and the shell installers put both commands on your `PATH`. On Windows, open a new terminal after installing to pick up the installer’s `PATH` change. The shell installer adds them under `~/.local/bin`. From a portable download, run them from the extracted folder or add that folder to your `PATH`. On macOS, both live in `FindWiz.app/Contents/MacOS/`.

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

On Windows, `fwz windows-search status <folder>` checks whether a folder is in the Windows Search index scope. Use `fwz windows-search include <folder>` to request inclusion.

## Build from source

Install the current [stable Rust toolchain](https://rustup.rs/). On Windows, use the MSVC Rust toolchain and Visual Studio C++ Build Tools. On macOS, install the Xcode Command Line Tools. On Ubuntu, follow the **Install Linux build and smoke-test dependencies** step in the [build workflow](.github/workflows/native-release.yml).

```sh
git clone https://github.com/Linkek/FindWiz.git
cd FindWiz
cargo build --locked --release --bin findwiz --bin findwiz-cli --bin fwz
cargo build --locked --release --no-default-features --bin findwiz-cli --bin fwz
```

The second command builds just the command line. Binaries are written to `target/release` by default.

<a name="spacewiz"></a>

## The Wiz family

FindWiz has siblings. Each one is a small native Rust tool, and every terminal command has a three-letter shortcut, so your muscle memory works across the whole set.

| Tool | What it does | Terminal commands |
| --- | --- | --- |
| [SpaceWiz](https://github.com/Linkek/SpaceWiz) | Shows what’s taking up space with a clickable disk map | `spacewiz-scan` · `swz` |
| **FindWiz** (you are here) | Finds files by name from an index you control | `findwiz-cli` · `fwz` |
| [CopyWiz](https://github.com/Linkek/CopyWiz) | Copies files fast *(coming soon)* | `copywiz` · `cwz` |

Lost a file? `fwz` it. Running out of room for it? `swz` shows you why. Need it somewhere else? `cwz` it there.

## License

The [FindWiz License 1.0](LICENSE) permits personal and business use, modification, and free redistribution under the same terms with the original notices. It prohibits selling the software and its forks. Third-party components retain their own licenses.
