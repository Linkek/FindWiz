<h1 align="center"><img src="assets/findwiz.svg" width="48" height="48" alt=""><br>FindWiz</h1>
<p align="center"><strong>Find that file.</strong></p>
<p align="center">Indexed filename search for Windows, macOS, and Linux. Choose the folders to index, then look up a file from your desktop or terminal.</p>
<p align="center">
  <a href="https://github.com/Linkek/FindWiz/releases/latest"><strong>Download FindWiz</strong></a>
  · <a href="https://linkek.github.io/FindWiz/">Try the search demo</a>
  · <a href="#command-line">Command line</a>
</p>
<p align="center"><img src="site/assets/social-card.png" width="720" alt="FindWiz filename search with an illustrative results list."></p>

## Install

Every desktop download includes the command-line tool. Find the [release notes](https://github.com/Linkek/FindWiz/releases/latest) and [SHA-256 checksums](https://github.com/Linkek/FindWiz/releases/latest/download/SHA256SUMS) on GitHub.

| System | Download | Setup |
| --- | --- | --- |
| Windows x64 | [Installer](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-windows-x64-setup.exe) or [portable ZIP](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-windows-x64-portable.zip) | Run the installer or extract the ZIP and open `findwiz.exe`. |
| macOS with Apple Silicon | [DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-apple-silicon.dmg) | On macOS 12 or later, open the image and copy FindWiz into Applications. |
| macOS with Intel | [DMG](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-macos-intel.dmg) | On macOS 12 or later, open the image and copy FindWiz into Applications. |
| Linux x64 | [Debian package](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.deb) or [tar archive](https://github.com/Linkek/FindWiz/releases/latest/download/findwiz-linux-x64.tar.gz) | Install the downloaded package with `sudo apt install ./findwiz-linux-x64.deb`, or extract the archive and run `./findwiz`. |

For scripted installation, download [install.ps1](https://github.com/Linkek/FindWiz/releases/latest/download/install.ps1) on Windows or [install.sh](https://github.com/Linkek/FindWiz/releases/latest/download/install.sh) on macOS and Linux. Run the downloaded script with PowerShell or `sh`. The current release is the default. To pin a release, pass `-Version v0.1.0` to the PowerShell script or `--version v0.1.0` to the shell script.

## Search your files

1. Open FindWiz and choose the folders you want to search. Indexing time depends on how many entries the folders contain and how quickly they can be read.
2. Enter part of a filename or folder name. The search is case-insensitive, and the results include locations.
3. Keep FindWiz’s background indexer running to pick up changes, or rebuild the index on demand. Enable startup if you want indexing to resume after you sign in.

The desktop app and CLI share a local index for your account. FindWiz indexes names and stores file locations without opening file contents.

### Search from your desktop launcher

**Windows.** The installer registers a Start menu shortcut you can find with **Win+S**. To make an existing local folder eligible for taskbar file results, explicitly include it in Windows Search. Windows maintains that index and controls when those results appear. [Windows Search setup and permissions](docs/windows-search.md)

**GNOME.** Install the Debian package and build your FindWiz index. Open Activities with the Super key and type part of a filename. FindWiz searches the existing index for that phrase, ignoring case. If FindWiz doesn’t appear in results, check **Settings → Search** and enable FindWiz. Sign out and back in if GNOME needs to reload the provider.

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
| `rebuild` | Refresh the index using saved folders. |
| `background` | Watch folders and update the index in the current terminal. |
| `startup status`, `startup enable`, `startup disable` | Check or change whether the indexer starts when you sign in. |

On Windows, `findwiz-cli windows-search status <folder>` checks whether a folder is in the Windows Search index scope. Use `findwiz-cli windows-search include <folder>` to request inclusion.

## Build from source

Install the current stable Rust toolchain. On Windows use the MSVC Rust toolchain and MSVC C++ Build Tools. On macOS install the Xcode Command Line Tools.

```sh
cargo build --locked --release --bin findwiz --bin findwiz-cli
cargo build --locked --release --no-default-features --bin findwiz-cli
```

The second command builds the CLI on its own. Binaries are written to `target/release` by default.

## SpaceWiz

FindWiz is a companion to [SpaceWiz](https://linkek.github.io/SpaceWiz/), the visual disk space analyzer for finding what takes up storage.

## License

The [FindWiz License 1.0](LICENSE) permits personal and business use, modification, and free redistribution under the same terms with the original notices. It prohibits selling the software and its forks. Third-party components retain their own licenses.
