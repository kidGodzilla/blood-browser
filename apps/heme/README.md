# Heme

Cross-platform native browser shell for [Blood Browser](../../README.md), written in Rust (`eframe` / `winit` + `wgpu`) and backed by Blood's shared-memory RGBA8 framebuffer shim.

## Architecture

```
Heme (Rust / winit / wgpu) ── CDP WebSocket ──► blood-browser serve --cdp
         ▲                                              │
         └──── double-buffered mmap RGBA8 file ─────────┘ (page process via Blood.attachFramebuffer)
```

- **Engine:** `stage/bin/blood-browser` (frozen headless engine binary with the local `pkg/app/cdp_framebuffer.blood` shim).
- **Shell:** `apps/heme` — compiles in ~1s incrementally without rebuilding Blood.
- **Transport:** CDP over ephemeral localhost WebSocket for commands/events + file-backed `mmap` premultiplied RGBA8 frames (zero PNG/base64 encoding).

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

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `Cmd/Ctrl + L` | Focus URL bar |
| `Cmd/Ctrl + T` | New tab |
| `Cmd/Ctrl + W` | Close active tab |
| `Cmd/Ctrl + R` | Reload |
| `Cmd/Ctrl + [` / `]` | Back / Forward |
| `Cmd/Ctrl + C` / `V` | Copy page selection / Paste text |
| Middle-click tab | Close tab |
