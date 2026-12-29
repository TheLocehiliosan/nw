# nw

Terminal reader for [NetHackWiki](https://nethackwiki.com/).

Download the wiki dump once, then browse articles offline with Vim-friendly
navigation, fuzzy page jump, in-page find, and terminal-optimized rendering.

## Quick start

```sh
cargo build --release
./target/release/nw update
./target/release/nw
```

If there is no local database yet, `nw` tells you to run `nw update` first.
`update` only downloads when the remote dump has changed (or the DB is missing).

## Commands

| Command | Description |
| --- | --- |
| `nw` | Open the interactive reader (fuzzy finder first) |
| `nw <title>` | Open a page in the interactive reader |
| `nw update` | Download / refresh the local wiki database |
| `nw print <title>` | Print a page to stdout and exit |
| `nw audit namespaces` | Namespace counts from the local DB |
| `nw audit templates` | Top templates by usage |
| `nw audit modules` | Evidence of Scribunto / `Module:` usage |
| `nw --help` | Full CLI help |

## Keys (interactive)

| Key | Action |
| --- | --- |
| `hjkl` / arrows | Scroll |
| `Ctrl-u` / `Ctrl-d` | Half-page scroll |
| `gg` / `G` / Home / End | Top / bottom |
| PageUp / PageDown / Space | Page scroll |
| `Tab` / `Shift-Tab` | Next / previous link |
| `Enter` | Follow link (wiki in-app, http(s) in browser) |
| `b` / Backspace | Back (restores scroll + selection) |
| `f` | Fuzzy page jump |
| `/` then `n` / `N` | In-page find |
| `o` | Open current page in the default browser |
| `?` | Help |
| `q` | Quit |

## Data location

Uses XDG on Linux and macOS:

- `$NW_DATA_DIR` if set
- else `$XDG_DATA_HOME/nw`
- else `~/.local/share/nw`

Override per invocation with `--data-dir`.

## Development

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```
