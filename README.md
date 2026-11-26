# seekertui

A social-free Soulseek terminal client built with Ratatui. It uses [slskd](https://github.com/slskd/slskd) for the Soulseek network connection and exposes the file sharing workflow: search, queue downloads, monitor downloads and uploads, and see share status. There are no chat, room, messaging, profile, or user browsing screens.

## First run

Build and launch the TUI:

```sh
cargo run --release
```

On first launch, the **Setup** tab walks you through connecting. You need a running [slskd](https://slskd.org/) instance. Install it on this PC or use an instance already running on your network, then configure your Soulseek login and share folders in its web interface. Create an API key there and enter the slskd URL and key in seekertui. The app checks the connection when you save.

slskd provides downloads for Windows, macOS, and Linux, plus Docker for systems where you prefer containers. Its setup instructions are at [slskd.org](https://slskd.org/). Once slskd is configured, seekertui works the same way on each platform.

You can also pass `--url` and `--api-key` at launch, or set `SLSKD_URL` and `SLSKD_API_KEY`. Values are saved in the user config directory at `seekertui/config.json`; the file is owner-only on Unix because it contains the API key.

## Controls

| Key | Action |
| --- | --- |
| `/` | Focus the search field |
| Type, then `Enter` | Search Soulseek |
| `↑` / `↓` | Select a result |
| `Enter` | Queue selected result |
| `1`–`5` / `Tab` | Setup, Search, Downloads, Uploads, Shares |
| `r` | Refresh connection or transfer list |
| `?` | Help |
| `Esc` | Clear search / close help |
| `q` | Quit |

Share folders and transfer directories are managed in slskd configuration. seekertui does not start a daemon or implement the Soulseek protocol itself.
