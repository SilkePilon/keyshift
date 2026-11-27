<p align="center">
  <img src="data/icons/io.github.SilkePilon.Keyshift.svg" width="112" alt="Keyshift">
</p>

<h1 align="center">Keyshift</h1>

<p align="center">
  Switch Claude Code and Codex between your subscription and API keys, from a GNOME app or the top bar.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/GNOME-49+-3584e4?style=flat-square&labelColor=241f31" alt="GNOME 49 or newer">
  <img src="https://img.shields.io/badge/GTK_4_+_libadwaita-1c71d8?style=flat-square&labelColor=241f31" alt="GTK 4 and libadwaita">
  <img src="https://img.shields.io/badge/Rust-2024-c64600?style=flat-square&labelColor=241f31" alt="Rust 2024">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-613583?style=flat-square&labelColor=241f31" alt="GPL-3.0-or-later"></a>
</p>

---

Claude Code and Codex can run on your plan (Claude Pro/Max, ChatGPT) or on a pay-as-you-go API key. Keyshift flips between them in one click. You can save as many API keys as you like; they're kept in your login keyring.

It also watches your plan's usage. When you're about to hit your 5-hour or weekly limit, it can switch to an API key and switch back once the limit resets. For API keys it shows how much credit you have left, in dollars or euros.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/app-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/app-light.png">
    <img src="docs/images/app-light.png" alt="The Keyshift window: Claude Max subscription selected, a Backup API key with $82.29 left, session and weekly usage bars, and automatic switching rules" width="420">
  </picture>
  &nbsp;&nbsp;
  <img src="docs/images/menu.png" alt="The top bar menu: usage bars for Claude Code and Codex, a credit card for the Backup key with spend per day, and the sign-in choices" width="320">
</p>

## Features

- **One-click switching** between your subscription and any number of named API keys, for Claude Code and Codex.
- **Top bar indicator:** each tool's logo with two slim bars for the session and weekly limits. When a tool is on an API key, it shows the credit left instead. Open it for reset times, credit, spend per day, and quick switching.
- **Automatic switching:** when the session or weekly usage reaches a percentage you choose, or you hit the limit, Keyshift switches to a fallback key. It switches back when the limit resets and sends a notification each time.
- **Credit left** for Anthropic and OpenAI keys, with an optional euro display.
- **Custom endpoints** per key, for gateways and proxies such as OpenRouter.
- A command-line tool for scripts and keyboard shortcuts.

## Build and install

You need GNOME 49 or newer (GTK 4.20 and libadwaita 1.8), Rust 1.89 or newer, and the GTK 4 and libadwaita development files:

| Distribution | Packages |
|---|---|
| Fedora | `sudo dnf install cargo gtk4-devel libadwaita-devel glib2-devel` |
| Ubuntu / Debian | `sudo apt install cargo libgtk-4-dev libadwaita-1-dev libglib2.0-dev-bin` |
| Arch | `sudo pacman -S rust gtk4 libadwaita` |

If your distribution's Rust is older than 1.89, install a newer one with [rustup](https://rustup.rs).

```sh
git clone https://github.com/SilkePilon/keyshift.git
cd keyshift
./install.sh
```

`install.sh` builds a release binary and installs everything for your user only, under `~/.local`:

- the `keyshift` binary, a desktop entry and the icons, so Keyshift shows up in the app grid;
- the top bar extension, enabled for you;
- a systemd user timer, `keyshift-auto.timer`, which runs the background check every 2 minutes.

GNOME Shell only picks up new extensions at login, so **log out and back in once** to see the top bar indicator. You can turn the indicator on or off from the app's menu.

To remove everything:

```sh
./install.sh --uninstall
```

Uninstalling keeps your saved keys (in the keyring) and your settings (`~/.config/keyshift`), so a reinstall picks them up again.

To run it straight from the source without installing, use `cargo run --release`.

### Command line

```
keyshift                                   open the app
keyshift status [--json]                   what each tool is using
keyshift use claude|codex subscription     switch to the subscription
keyshift use claude|codex <key name>       switch to a saved key
keyshift add claude|codex <name> < keyfile save a key (read from stdin)
keyshift usage                             refresh and print usage and credit
keyshift credit claude <name> <balance> < admin-key-file
keyshift currency usd|eur
```

Run `keyshift --help` for everything.

## How it works

### What Keyshift changes

Keyshift switches a tool by editing that tool's own config files. It only touches the entries listed here, and it writes every file atomically (temporary file, then rename) so a file is never left half-written.

| Tool | Subscription | API key |
|---|---|---|
| Claude Code | Removes the keys it added from the `env` block of `~/.claude/settings.json`. Your login in `~/.claude/.credentials.json` is never touched. | Sets `ANTHROPIC_API_KEY` in that `env` block, or `ANTHROPIC_AUTH_TOKEN` for gateways, plus `ANTHROPIC_BASE_URL` if the key has a custom endpoint. It also marks the key as approved in `~/.claude.json`, so Claude Code doesn't ask "use this API key?". |
| Codex | Puts back your ChatGPT login (`~/.codex/auth.json`) from the copy it saved in your keyring. | First saves your ChatGPT login to the keyring, then writes the API key to `auth.json`, the same way `codex login --with-api-key` does. A custom endpoint goes in `openai_base_url` in `~/.codex/config.toml`. |

New sessions use the new sign-in. Sessions already running may keep the old one until you restart them.

### Where data comes from

| What | Source |
|---|---|
| Which mode is active | Read from the config files above every time, so changes you make by hand show up too. |
| Claude usage | The endpoint Claude Code's `/usage` command uses, read-only and at most every 5 minutes. Keyshift uses the login token Claude Code already has, only while it's valid, and never refreshes it, so Claude Code stays signed in. Otherwise it uses the copy Claude Code caches in `~/.claude.json`. A hit limit is detected from Claude Code's session logs in `~/.claude/projects`. |
| Codex usage | The usage numbers Codex writes to its session logs in `~/.codex/sessions`. No network. |
| Credit left | Neither Anthropic nor OpenAI lets a normal API key read its balance. You enter your balance once, with an **admin key**, and Keyshift subtracts what your organization has spent since, using the official cost APIs: Anthropic's [Usage & Cost Analytics API](https://platform.claude.com/docs/en/manage-claude/usage-cost-analytics-api) and OpenAI's `/v1/organization/costs`. Anthropic's data is usually about an hour behind. |
| Euro amounts | The European Central Bank reference rate, via [frankfurter.dev](https://frankfurter.dev), with the ECB's own daily feed as a fallback. Cached for 6 hours. |

Keyshift only talks to `api.anthropic.com`, `api.openai.com`, `api.frankfurter.dev` and `www.ecb.europa.eu`, and only for the features above. There's no telemetry.

### Where data is saved

| What | Where |
|---|---|
| API keys, admin keys, the backed-up Codex login | Your login keyring (Secret Service, the same place GNOME stores Wi-Fi passwords). You can see them in Passwords and Keys as "Keyshift: …". |
| Key names, endpoints, rules, currency | `~/.config/keyshift/profiles.json`. No secrets, only a short fingerprint of each key so Keyshift can tell which one is active without unlocking the keyring. |
| Last usage, credit and exchange rate, auto-switch status | `~/.local/state/keyshift/state.json` |

While a Claude API key is active, the key itself also sits in `~/.claude/settings.json`, because that's where Claude Code reads it. Keyshift makes that file readable only by you and takes the key out again when you switch back.

## Notes

- Keyshift is an independent project, not made by or affiliated with Anthropic or OpenAI. Claude and the OpenAI logo are their owners' trademarks.
- The Claude usage endpoint isn't a public API and may change. Keyshift falls back to Claude Code's own cached numbers when it can't read it.
- Admin keys need an organization. Individual Claude Console accounts can create one under Settings → Organization.

## License

[GPL-3.0-or-later](LICENSE)
