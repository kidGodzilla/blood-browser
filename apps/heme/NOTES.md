# Heme Engineering Notes

Reference notes for future sessions working on **Heme** and Blood Browser's framebuffer shim.

## 1. Architectural Decisions

- **Why out-of-process Rust (`eframe` / `winit` + `wgpu`) instead of Swift or Blood/C:**
  - Keeps `blood-browser` clean with zero GUI toolkit dependencies (Cocoa/X11/Wayland/Win32) in its headless/Docker/CI builds and preserves Blood's process-per-page crash isolation (`docs/ARCHITECTURE.md`).
  - Avoids Blood 0.0.21's 1–15 min / ~17–20 GB source builds during UI iteration: `apps/heme` compiles incrementally in ~1 s.
  - Cross-platform (`wgpu` uses native Metal on macOS, Vulkan on Linux, DX12 on Windows) with mature crates for windowing, HiDPI, `memmap2`, WebSockets, and `arboard` clipboard.
  - Blood's `raster.Bitmap` outputs **premultiplied RGBA8** (`pkg/raster/types.blood`), which uploads directly via `wgpu::Queue::write_texture` into an `Rgba8UnormSrgb` GPU texture with zero CPU copy or color conversion.

## 2. Blood-Side Framebuffer Shim (`pkg/app`)

Implemented as a minimal, self-contained extension to `pkg/app` so Blood builds once and GUI shells never need to modify the engine for chrome/UX work.

### Modified / Added Files in `pkg/app`

- `pkg/app/cdp_framebuffer.blood` (new) — `Framebuffer` state, `Blood.*` command handlers, `fb_tick` / `fb_one` paint loop, `pointer_info` CSS cursor + `<a href>` resolution, and `fb_pointer_update`.
- `pkg/app/cdp_page.blood` — added `fbs: Vec<Framebuffer>` to `Cdp`, added `fb_open`/`fb_write`/`fb_close` to `priv service Replies`, wired `fb_tick` into `cdp_page`, and ensured deterministic FD cleanup on session detach, tab close (`gone`), and page loop exit.
- `pkg/app/cdp_cycle.blood` — implemented `fb_open`/`fb_write`/`fb_close` on `Replies.Wire` using `std.sys.Fs` (`open(..., .ReadWriteNoFollow)`, `size`, `write_at`, `close`, `std.os.into_raw`/`from_raw`). **Zero new C FFI symbols** in `pkg/app/package.blood`, works on macOS and Linux, and preserves `at_baseline()` FD leak checks for worker reuse.
- `pkg/app/cdp_commands.blood` — routed `Blood.attachFramebuffer`, `Blood.detachFramebuffer`, and `Blood.framebufferAck` in `page_command`.
- `pkg/app/cdp_input.blood` — added `cursor` and `hover_url` to `InputState` and called `fb_pointer_update` after hit-testing in `mouse_command` when `!c.fbs.is_empty()`.

### Build & Typecheck Commands

```sh
# Fast type/ownership check (~50s)
~/.blood/bin/blood check pkg/app

# Full binary build into stage/bin/blood-browser (~1m20s on 128 GB Apple Silicon)
./install.sh build --prefix "$PWD/stage"
```

## 3. Framebuffer CDP Protocol Contract

All commands run on a flattened page CDP session (`sessionId`).

### `Blood.attachFramebuffer`

Accepted on page sessions over local loopback or `--remote-debugging-pipe` connections (caller-supplied `path` is rejected). Blood's front process creates an exclusive `0600` file of `slots * slotBytes` bytes inside a private `0700` directory and returns its `path` for the client to `mmap` read-only:

```json
{
  "slotBytes": 16777216,
  "slots": 3,
  "minIntervalMs": 8,
  "maxFramesInFlight": 2,
  "maxWidth": 0,
  "maxHeight": 0
}
```

- `slots`: clamped to `2..=4` (default `2`).
- `slotBytes`: `4096..=268_435_456` (256 MiB max per slot).
- `minIntervalMs`: clamped to `1..=1000` (default `16` ~= 60 fps; set `8` for 120 Hz).
- `maxFramesInFlight`: defaults to `max(1, slots - 1)` so the writer never overwrites the slot currently being displayed/read by the GUI.
- Response: `{ "ok": true, "path": "/tmp/blood-fb-.../fb-....rgba", "slots": 3, "slotBytes": ..., "minIntervalMs": 8, "maxFramesInFlight": 2 }`.

### `Blood.framebufferReady` (event)

```json
{
  "seq": 42,
  "overflow": false,
  "slot": 1,
  "offset": 16777216,
  "byteLength": 4096000,
  "width": 1280,
  "height": 800,
  "deviceScaleFactor": 2,
  "viewportWidth": 640,
  "viewportHeight": 400,
  "scrollX": 0,
  "scrollY": 120,
  "contentWidth": 640,
  "contentHeight": 2400,
  "cursor": "pointer",
  "hoverUrl": "https://example.com/about",
  "caret": { "x": 24, "y": 115.75, "h": 22.5 },
  "timestamp": 1798376940.705
}
```

- **Pixel format:** Premultiplied RGBA8, tightly packed (`width * 4` bytes/row, top row first), written at `offset = slot * slotBytes`.
- **Overflow handling:** If `width * height * 4 > slotBytes`, Blood emits `overflow: true`, `byteLength: 0`, and `requiredBytes: <bytes>` without writing out of bounds. Heme responds by growing/remapping the file and re-calling `Blood.attachFramebuffer`.
- **Performance note:** `fb_one` skips `blake3` pixel hashing when `marks != fb.marks` (dirty DOM/style/scroll/animation frames), only hashing during periodic 250 ms `FB_LOOK` canvas polls.
- **Selection & canvas snapshot note:** `fb_one` MUST call `p.screenshot_clip(...)` before `screenshot(...)` (not `screenshot` directly) so `snapshot_ranges(mut p)` copies the live selection range from the JS realm heap into `view.selected_range` and `cv_prepare` snapshots `<canvas>` surfaces. `cdp_input.blood` also sets `fb.dirty = true` on button press/release, drag moves (`buttons != 0`), and key/text input so selection highlights and typing repaint immediately without waiting for `FB_LOOK`.

### `Blood.framebufferAck`

```json
{ "seq": 42 }
```

Decrements the in-flight counter so the next ring slot can be painted.

### `Blood.detachFramebuffer`

Closes the file descriptor and stops emitting frames for the session. Also happens automatically on session detach, tab close, or page teardown.

### `Blood.pointerState` (event)

Emitted immediately on `Input.dispatchMouseEvent` whenever `cursor` or `hoverUrl` changes (even if no pixels changed):

```json
{ "cursor": "pointer", "hoverUrl": "https://example.com/hello" }
```

## 4. Heme Layout (`apps/heme/src`)

- `src/framebuffer.rs` — `ShmFramebuffer` (read-only `memmap2::Mmap` of Blood's front-managed shm file, triple-buffered, 512 KiB-aligned slot sizing).
- `src/cdp.rs` — `BloodClient`: spawns `blood-browser serve --cdp --remote-debugging-pipe --no-startup-window --process-per-page --page-memory-mb 1536 --disable-back-forward-cache` over Unix fds 3/4 (zero localhost TCP port, clean child exit on EOF; WebSocket fallback on non-Unix), runs `heme-cdp` transport thread, forwards `Runtime.consoleAPICalled` / `Runtime.exceptionThrown` + JS REPL evaluations, and wakes `egui::Context::request_repaint()` on every engine event.
- `src/main.rs` — `HemeApp`: custom crimson `H` dock icon (`heme_icon()`), recessed tab strip + elevated toolbar + pill omnibox with scheme icon & crimson focus ring, vector Back/Forward/Reload/Console icons, `2x` HiDPI default with `2x`/`1x` pill, live process-tree RSS MB readout, GPU viewport blit, auto-contrast 530 ms blinking `<input>`/`<textarea>` caret overlay, overlay scrollbars, hover URL pill, right-click context menu, toggleable DevTools Console / JS REPL drawer (`Cmd+Option+I`), OS cursor mapping, per-frame coalesced input forwarding, clipboard bridge, crash recovery, and JS dialog modal.

## 5. Benchmarks & Memory Profile (Apple Silicon macOS)

Measured on a dense 150-card page with borders and `box-shadow`:

| Mode | Initial Shim | After `Scene` Cache + `spare_px` Reuse + Start-of-Paint Pacing |
| --- | ---: | ---: |
| `1x` (`1280×800`, 4.1 MB/frame) | 5.9 ms (170 fps) | **2.6 ms (384 fps)** |
| `2x` (`2560×1600`, 16.4 MB/frame) | 19.1 ms (52 fps) | **9.3 ms (108 fps)** |

Process-tree RSS on `https://example.com` at `2x` Retina (`1280×860`):
- `heme`: ~141 MB (~20 MB Rust heap + ~49 MB Metal/IOSurface swapchain & texture + ~48 MB 3-slot 2× shm)
- `blood-browser` front: ~5.6 MB (launched with `--no-startup-window --process-per-page` so zero idle spare worker)
- `blood-browser` page worker: ~128 MB (~32 MB engine/DOM + ~80 MB loaded macOS system fonts + ~16 MB reusable 2× pixel buffer)
- Background tabs detach their framebuffer (`Blood.detachFramebuffer`), freeing their shm `Mmap` + Blood's `spare_px` and dropping background paint CPU to 0%.

## 6. Known Gaps & Next Steps

### High-Value GUI / Protocol Improvements (No Engine Rewrite Needed)
- **Trackpad / wheel feel:** Tune `MouseWheel` delta scaling & momentum vs `Page` scroll speed; add pinch-to-zoom once engine supports `pageScaleFactor != 1`.
- **Right-click context menu:** Query hovered link/image/selection via CDP or `Blood.pointerState` to show Copy, Open Link in New Tab, Back/Forward/Reload, Inspect.
- **Native `<select>` & file chooser wiring:** Hook `Page.fileChooserOpened` to native file dialog (`rfd` crate) and downloads to `Browser.setDownloadBehavior`.
- **Pipe transport:** Switch `BloodClient` from localhost WebSocket to `--remote-debugging-pipe` (fd 3/4) to avoid opening any local TCP port.
- **DevTools / console drawer:** Hook `Runtime.consoleAPICalled` + `Runtime.evaluate` into a toggleable bottom panel in Heme.

### Engine-Level Speed & Memory Opportunities (in Blood Browser)
- **Parallel horizontal-strip rasterization:** Split large viewports into 4–8 strips painted concurrently via `std.tasks.Tasks` for heavy sites.
- **Scroll-blit + dirty-strip repaint:** Shift overlapping rows on pure `scroll_y` changes and rasterize only the newly exposed strip.
- **Shared/mmap'd system fonts (`FontDb`):** Currently each page worker reads ~80 MB of macOS system font files into heap on first layout/paint; `mmap`-sharing font files read-only across page workers would cut per-tab RSS from ~128 MB down to ~35–45 MB.
- **IME & caret:** Needs `NSTextInputClient`/composition event forwarding for full international text editing (single-line `<input>` and `<textarea>` blinking caret overlay is already wired).
- **No audio/video playback, WebRTC, or site-per-process iframe isolation** (see `docs/SUPPORT.md`).
