# seekertui

A social-free Soulseek terminal client built with Ratatui. It uses [slskd](https://github.com/slskd/slskd) for the Soulseek network connection and exposes the file sharing workflow: search, queue downloads, monitor downloads and uploads, and see share status. There are no chat, room, messaging, profile, or user browsing screens.

## First run

Build and launch the TUI:

```sh
cargo run --release
```

On first launch, the **Setup** tab offers two paths:

- Press `d` to create a local slskd container with Docker. Enter your Soulseek login and choose shared/download folders; seekertui generates and saves the API key for you.
- Press `e` to connect to an existing [slskd](https://slskd.org/) instance. Enter its URL and API key.

Local setup requires Docker Desktop or Docker Engine to be installed and running. It creates a `seekertui-slskd` container and configures the API key automatically. slskd provides native downloads for Windows, macOS, and Linux at [slskd.org](https://slskd.org/) if you prefer to install it separately. seekertui works the same way on each platform.

To install seekertui from a source checkout on Linux or macOS:

```sh
./install.sh
```

This builds the release binary and installs it to `~/.local/bin`. Use `./install.sh --prefix DIR` to choose a different prefix, or `./install.sh --offline` to build without accessing crates.io. The script requires Rust/Cargo; local slskd setup is available in the app and requires Docker.

## Publish to GitHub

After authenticating with `gh auth login -h github.com`, run:

```sh
./publish.sh
```

The script creates `soltros/seekertui` as a public repository (or makes the existing repository public), pushes `main`, and verifies the visibility. Set `GITHUB_REPOSITORY=owner/name` to publish under another account or organization.

You can also pass `--url` and `--api-key` at launch, or set `SLSKD_URL` and `SLSKD_API_KEY`. Values are saved in the user config directory at `seekertui/config.json`; the file is owner-only on Unix because it contains the API key.

seekertui creates and reads `config.json` automatically. It stores the slskd URL and API key plus local setup values (Soulseek login and folder paths), so setup survives restarts. On Linux/macOS the file is under `~/.config/seekertui/config.json`; edit it while seekertui is closed if needed. The local slskd YAML and Docker data are under `~/.local/share/seekertui/slskd/`.

## Controls

| Key | Action |
| --- | --- |
| `/` | Focus the search field |
| Type, then `Enter` | Search Soulseek |
| `↑` / `↓` | Select a result (ranked by peer upload speed) |
| `Space` | Mark/unmark a result for batch queueing |
| `a` | Mark all visible results |
| `Enter` | Search, or queue marked results/current result |
| `f` | Queue visible matches in the selected peer folder |
| `Enter` | Expand/collapse a selected transfer folder |
| `x` / `Delete` | Cancel selected transfer or all files in a selected folder |
| `C` then `y` | Cancel and remove every tracked download (`Esc` cancels confirmation) |
| `1`–`4` / `Tab` | Switch sections; Setup is hidden while connected |
| `r` | Refresh outside Search; in Search it types `r` |
| `?` | Help |
| `Esc` | Clear search / close help |
| `q` | Quit |

Mouse is optional: click the top bar to switch sections, click a search result to select it, double-click a result to queue it, and use the wheel to move through results or transfers. Click a transfer folder to expand or collapse it; right-click a file to cancel and remove it. In Setup, the wheel changes the selected field and clicks choose a setup option or field.

Share folders and transfer directories are managed in slskd configuration. seekertui does not start a daemon or implement the Soulseek protocol itself.
