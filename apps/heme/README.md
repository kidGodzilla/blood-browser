# Heme

Cross-platform native browser shell for [Blood Browser](../../README.md), written in Rust (`eframe` / `winit` + `wgpu`) and backed by Blood's shared-memory RGBA8 framebuffer shim.

## Architecture

```
Heme (Rust / winit / wgpu) ── CDP pipe (fd 3/4) ──► blood-browser serve --cdp --remote-debugging-pipe
         ▲                                                  │
         └──── read-only triple-buffered mmap RGBA8 ────────┘ (front-owned shm via Blood.attachFramebuffer)
```

- **Engine:** `stage/bin/blood-browser` (frozen headless engine binary with the `pkg/app/cdp_framebuffer.blood` shim).
- **Shell:** `apps/heme` — compiles in ~1s incrementally without rebuilding Blood.
- **Transport:** CDP over `--remote-debugging-pipe` (fds 3/4 on Unix, zero localhost TCP ports, automatic child exit on parent death) + front-owned read-only `mmap` premultiplied RGBA8 frames (zero PNG/base64 encoding).

See [NOTES.md](NOTES.md) for full protocol specs, Blood-side shim details, and next steps.

## Quickstart

### 1. Build the patched Blood Browser binary (once)

Requires Clang 16+ and ~17–20 GB RAM (takes ~1–2 min on 128 GB Apple Silicon):

```sh
./install.sh doctor
./install.sh build --prefix "$PWD/stage"
```

This installs the patched engine binary at `stage/bin/blood-browser`.

### 2. Build and run Heme

```sh
cargo build --manifest-path apps/heme/Cargo.toml --release
./apps/heme/target/release/heme https://example.com
```

Override the engine binary path with `--bin /path/to/blood-browser` or `HEME_BLOOD_BIN`.
Without either, Heme looks beside its own executable, then in the repository's `stage/bin`; never in the working directory.

The profile is stored per user: `~/Library/Application Support/Heme` on macOS, `$XDG_DATA_HOME/Heme` on Linux, `%LOCALAPPDATA%\Heme` on Windows.

A page may open one pop-up within five seconds of a click or key press; others are closed and named in the banner.

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `Cmd/Ctrl + L` | Focus URL bar |
| `Cmd/Ctrl + T` | New tab |
| `Cmd/Ctrl + W` | Close active tab |
| `Cmd/Ctrl + R` | Reload |
| `Cmd/Ctrl + [` / `]` | Back / Forward |
| `Cmd/Ctrl + C` / `X` / `V` | Copy / Cut page selection, Paste text |
| `Cmd+Option+I` / `Ctrl+Shift+I` | Toggle Console / JS REPL drawer |
| `Cmd/Ctrl + 1..9` | Switch to tab 1–9 |
| Right-click page | Context menu (Back, Forward, Reload, Copy, Open/Copy Link, Console) |
| Middle-click tab | Close tab |
