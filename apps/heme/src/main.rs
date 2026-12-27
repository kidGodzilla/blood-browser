mod cdp;
mod framebuffer;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use eframe::wgpu;
use egui::{
    Align, Color32, CornerRadius, CursorIcon, Event, Key, Layout, Modifiers, PointerButton, Pos2,
    Rect, Sense, Stroke, TextureId, Vec2,
};

use crate::cdp::{BloodClient, CaretRect, EngineEvent, FrameReady, JsDialog};
use crate::framebuffer::{ShmFramebuffer, DEFAULT_SLOTS};

const HOME_URL: &str = "https://example.com";

fn main() -> eframe::Result<()> {
    let (start_url, bin_override) = parse_args();
    let binary = find_blood_binary(bin_override);

    let mut wgpu_setup = eframe::egui_wgpu::WgpuSetupCreateNew::default();
    wgpu_setup.power_preference = wgpu::PowerPreference::LowPower;
    wgpu_setup.device_descriptor = Arc::new(|adapter| {
        let base_limits = if adapter.get_info().backend == wgpu::Backend::Gl {
            wgpu::Limits::downlevel_webgl2_defaults()
        } else {
            wgpu::Limits::default()
        };
        wgpu::DeviceDescriptor {
            label: Some("heme wgpu device"),
            required_features: wgpu::Features::default(),
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: 8192,
                ..base_limits
            },
            memory_hints: wgpu::MemoryHints::MemoryUsage,
        }
    });
    let wgpu_options = eframe::egui_wgpu::WgpuConfiguration {
        wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(wgpu_setup),
        ..Default::default()
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Heme")
            .with_icon(heme_icon())
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([420.0, 320.0]),
        wgpu_options,
        ..Default::default()
    };

    eframe::run_native(
        "Heme",
        options,
        Box::new(move |cc| {
            let app = HemeApp::new(cc, binary, start_url)?;
            Ok(Box::new(app))
        }),
    )
}

fn parse_args() -> (String, Option<PathBuf>) {
    let mut args = std::env::args().skip(1);
    let mut url: Option<String> = None;
    let mut bin: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bin" => {
                if let Some(p) = args.next() {
                    bin = Some(PathBuf::from(p));
                }
            }
            _ if !arg.starts_with('-') && url.is_none() => {
                url = Some(normalize_url(&arg));
            }
            _ => {}
        }
    }
    (url.unwrap_or_else(|| HOME_URL.to_string()), bin)
}

fn find_blood_binary(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    if let Ok(p) = std::env::var("HEME_BLOOD_BIN") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    let candidates = [
        PathBuf::from("stage/bin/blood-browser"),
        PathBuf::from("../../stage/bin/blood-browser"),
        PathBuf::from("../stage/bin/blood-browser"),
    ];
    for c in candidates {
        if c.exists() {
            return c;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("blood-browser");
            if sibling.exists() {
                return sibling;
            }
        }
    }
    PathBuf::from("blood-browser")
}

struct GpuSurface {
    texture: wgpu::Texture,
    id: TextureId,
    width: u32,
    height: u32,
}

impl GpuSurface {
    fn upload(
        slot: &mut Option<GpuSurface>,
        rs: &eframe::egui_wgpu::RenderState,
        width: u32,
        height: u32,
        bytes: &[u8],
    ) {
        let needs_new = match slot {
            Some(s) => s.width != width || s.height != height,
            None => true,
        };
        if needs_new {
            let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("heme-viewport"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let id = match slot {
                Some(existing) => {
                    rs.renderer
                        .write()
                        .update_egui_texture_from_wgpu_texture(
                            &rs.device,
                            &view,
                            wgpu::FilterMode::Linear,
                            existing.id,
                        );
                    existing.id
                }
                None => rs.renderer.write().register_native_texture(
                    &rs.device,
                    &view,
                    wgpu::FilterMode::Linear,
                ),
            };
            *slot = Some(GpuSurface {
                texture,
                id,
                width,
                height,
            });
        }
        if let Some(s) = slot.as_ref() {
            rs.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &s.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width * 4),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
}

struct Tab {
    id: u64,
    target_id: String,
    session_id: String,
    url: String,
    title: String,
    loading: bool,
    shm: Option<ShmFramebuffer>,
    surface: Option<GpuSurface>,
    last_sent_size: (u32, u32, u32), // (w, h, dpr_x100)
    viewport_w: f32,
    viewport_h: f32,
    scroll_x: f32,
    scroll_y: f32,
    content_w: f32,
    content_h: f32,
    cursor: String,
    hover_url: String,
    caret: Option<CaretRect>,
    caret_epoch: Instant,
    frame_times: VecDeque<Instant>,
    fps: f32,
}

impl Tab {
    fn label(&self) -> String {
        if !self.title.is_empty() {
            self.title.clone()
        } else if !self.url.is_empty() {
            self.url
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .to_string()
        } else {
            "New Tab".into()
        }
    }
}

struct HemeApp {
    client: BloodClient,
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: u64,
    url_input: String,
    focus_url: bool,
    url_editing: bool,
    viewport_focused: bool,
    last_mouse_css: Option<(f32, f32)>,
    last_click_at: Instant,
    last_click_pos: Pos2,
    click_count: i32,
    dialog: Option<JsDialog>,
    dialog_input: String,
    banner_error: Option<String>,
    clipboard: Option<arboard::Clipboard>,
    last_viewport_rect: Rect,
    dark_mode: bool,
    hidpi: bool,
    rss_mb: f32,
    rss_checked_at: Instant,
}

impl HemeApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        binary: PathBuf,
        start_url: String,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let dark_mode = cc.egui_ctx.style().visuals.dark_mode;
        let data_dir = std::env::temp_dir().join("heme-profile");
        let client = BloodClient::launch(binary, Some(data_dir), cc.egui_ctx.clone())?;
        let mut app = Self {
            client,
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            url_input: start_url.clone(),
            focus_url: false,
            url_editing: false,
            viewport_focused: true,
            last_mouse_css: None,
            last_click_at: Instant::now(),
            last_click_pos: Pos2::ZERO,
            click_count: 0,
            dialog: None,
            dialog_input: String::new(),
            banner_error: None,
            clipboard: arboard::Clipboard::new().ok(),
            last_viewport_rect: Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 780.0)),
            dark_mode,
            hidpi: true,
            rss_mb: 0.0,
            rss_checked_at: Instant::now() - std::time::Duration::from_secs(10),
        };
        let dpr = app.effective_dpr(cc.egui_ctx.pixels_per_point());
        app.open_new_tab(start_url, 1280, 780, dpr);
        Ok(app)
    }

    fn effective_dpr(&self, native_dpr: f32) -> f32 {
        if self.hidpi {
            native_dpr.max(1.0)
        } else {
            1.0
        }
    }

    fn refresh_rss(&mut self) {
        if self.rss_checked_at.elapsed().as_secs_f32() < 2.0 {
            return;
        }
        self.rss_checked_at = Instant::now();
        self.rss_mb = measure_tree_rss_mb(std::process::id(), self.client.child_pid());
    }

    fn detach_tab_shm(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get_mut(index) {
            if !tab.session_id.is_empty() && tab.shm.is_some() {
                self.client.detach_framebuffer(&tab.session_id);
            }
            tab.shm = None;
        }
    }

    fn ensure_active_shm(&mut self, ctx: &egui::Context) {
        let dpr = self.effective_dpr(ctx.pixels_per_point());
        let w = (self.last_viewport_rect.width().round() as u32).max(320);
        let h = (self.last_viewport_rect.height().round() as u32).max(240);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.shm.is_some() || tab.session_id.is_empty() {
            return;
        }
        match ShmFramebuffer::for_viewport(tab.id, DEFAULT_SLOTS, w, h, dpr) {
            Ok(shm) => {
                self.client.reattach_framebuffer(
                    &tab.session_id,
                    &shm.path_str(),
                    shm.slot_bytes(),
                    shm.slots(),
                );
                tab.shm = Some(shm);
            }
            Err(e) => self.banner_error = Some(e),
        }
    }

    fn switch_active_tab(&mut self, new_idx: usize, ctx: &egui::Context) {
        if new_idx >= self.tabs.len() || new_idx == self.active {
            return;
        }
        let old = self.active;
        self.detach_tab_shm(old);
        self.active = new_idx;
        self.url_input = self.tabs[new_idx].url.clone();
        self.url_editing = false;
        self.ensure_active_shm(ctx);
    }

    fn open_new_tab(&mut self, url: String, w: u32, h: u32, dpr: f32) {
        if !self.tabs.is_empty() {
            let old = self.active;
            self.detach_tab_shm(old);
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let shm = match ShmFramebuffer::for_viewport(id, DEFAULT_SLOTS, w, h, dpr) {
            Ok(s) => s,
            Err(e) => {
                self.banner_error = Some(e);
                return;
            }
        };
        self.client.create_tab(
            id,
            url.clone(),
            shm.path_str(),
            shm.slot_bytes(),
            shm.slots(),
            w,
            h,
            dpr,
            self.dark_mode,
        );
        self.tabs.push(Tab {
            id,
            target_id: String::new(),
            session_id: String::new(),
            url: url.clone(),
            title: String::new(),
            loading: true,
            shm: Some(shm),
            surface: None,
            last_sent_size: (w, h, (dpr * 100.0).round() as u32),
            viewport_w: w as f32,
            viewport_h: h as f32,
            scroll_x: 0.0,
            scroll_y: 0.0,
            content_w: w as f32,
            content_h: h as f32,
            cursor: "default".into(),
            hover_url: String::new(),
            caret: None,
            caret_epoch: Instant::now(),
            frame_times: VecDeque::with_capacity(64),
            fps: 0.0,
        });
        self.active = self.tabs.len() - 1;
        self.url_input = url;
        self.url_editing = false;
    }

    fn attach_popup_tab(&mut self, target_id: String, url: String, title: String, dpr: f32) {
        if !self.tabs.is_empty() {
            let old = self.active;
            self.detach_tab_shm(old);
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let w = (self.last_viewport_rect.width().round() as u32).max(320);
        let h = (self.last_viewport_rect.height().round() as u32).max(240);
        let Ok(shm) = ShmFramebuffer::for_viewport(id, DEFAULT_SLOTS, w, h, dpr) else {
            return;
        };
        self.client.attach_existing_target(
            id,
            target_id.clone(),
            shm.path_str(),
            shm.slot_bytes(),
            shm.slots(),
            w,
            h,
            dpr,
            self.dark_mode,
        );
        self.tabs.push(Tab {
            id,
            target_id,
            session_id: String::new(),
            url: url.clone(),
            title,
            loading: true,
            shm: Some(shm),
            surface: None,
            last_sent_size: (w, h, (dpr * 100.0).round() as u32),
            viewport_w: w as f32,
            viewport_h: h as f32,
            scroll_x: 0.0,
            scroll_y: 0.0,
            content_w: w as f32,
            content_h: h as f32,
            cursor: "default".into(),
            hover_url: String::new(),
            caret: None,
            caret_epoch: Instant::now(),
            frame_times: VecDeque::with_capacity(64),
            fps: 0.0,
        });
        self.active = self.tabs.len() - 1;
        self.url_input = url;
    }

    fn close_tab(
        &mut self,
        index: usize,
        ctx: &egui::Context,
        rs: Option<&eframe::egui_wgpu::RenderState>,
    ) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        if let (Some(surf), Some(rs)) = (tab.surface, rs) {
            rs.renderer.write().free_texture(&surf.id);
        }
        if !tab.target_id.is_empty() {
            self.client.close_tab(tab.session_id, tab.target_id);
        }
        if self.tabs.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        if !self.url_editing {
            self.url_input = self.tabs[self.active].url.clone();
        }
        self.ensure_active_shm(ctx);
    }

    fn process_engine_events(
        &mut self,
        ctx: &egui::Context,
        rs: Option<&eframe::egui_wgpu::RenderState>,
    ) {
        let dpr = self.effective_dpr(ctx.pixels_per_point());
        for ev in self.client.drain_events() {
            match ev {
                EngineEvent::TabAttached {
                    tab_id,
                    target_id,
                    session_id,
                } => {
                    if let Some((idx, tab)) = self
                        .tabs
                        .iter_mut()
                        .enumerate()
                        .find(|(_, t)| t.id == tab_id)
                    {
                        tab.target_id = target_id;
                        tab.session_id = session_id.clone();
                        // If the user switched away before attach finished, release shm immediately.
                        if idx != self.active {
                            self.client.detach_framebuffer(&session_id);
                            tab.shm = None;
                        }
                    }
                }
                EngineEvent::TargetInfo {
                    target_id,
                    url,
                    title,
                } => {
                    if let Some((idx, tab)) = self
                        .tabs
                        .iter_mut()
                        .enumerate()
                        .find(|(_, t)| t.target_id == target_id)
                    {
                        if !url.is_empty() {
                            tab.url = url;
                        }
                        if !title.is_empty() {
                            tab.title = title;
                        }
                        if idx == self.active && !self.url_editing && !tab.url.is_empty() {
                            self.url_input = tab.url.clone();
                        }
                    }
                }
                EngineEvent::Navigated { session_id, url } => {
                    if let Some((idx, tab)) = self
                        .tabs
                        .iter_mut()
                        .enumerate()
                        .find(|(_, t)| t.session_id == session_id)
                    {
                        tab.url = url.clone();
                        if idx == self.active && !self.url_editing {
                            self.url_input = url;
                        }
                    }
                }
                EngineEvent::LoadingChanged {
                    session_id,
                    loading,
                } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.session_id == session_id) {
                        tab.loading = loading;
                    }
                }
                EngineEvent::FrameReady(f) => {
                    self.handle_frame_ready(rs, f);
                }
                EngineEvent::PointerState {
                    session_id,
                    cursor,
                    hover_url,
                } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.session_id == session_id) {
                        tab.cursor = cursor;
                        tab.hover_url = hover_url;
                    }
                }
                EngineEvent::ClipboardText { text } => {
                    if let Some(cb) = &mut self.clipboard {
                        let _ = cb.set_text(text);
                    }
                }
                EngineEvent::JsDialog(d) => {
                    self.dialog_input = d.default_prompt.clone();
                    self.dialog = Some(d);
                }
                EngineEvent::PopupCreated {
                    target_id,
                    url,
                    title,
                } => {
                    self.attach_popup_tab(target_id, url, title, dpr);
                }
                EngineEvent::TargetClosed { target_id } => {
                    if let Some(idx) = self.tabs.iter().position(|t| t.target_id == target_id) {
                        let removed = self.tabs.remove(idx);
                        if let (Some(surf), Some(rs)) = (removed.surface, rs) {
                            rs.renderer.write().free_texture(&surf.id);
                        }
                        if self.tabs.is_empty() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        } else {
                            if self.active >= self.tabs.len() {
                                self.active = self.tabs.len() - 1;
                            }
                            self.ensure_active_shm(ctx);
                        }
                    }
                }
                EngineEvent::Error(msg) => {
                    self.banner_error = Some(msg);
                }
            }
        }
    }

    fn handle_frame_ready(
        &mut self,
        rs: Option<&eframe::egui_wgpu::RenderState>,
        f: FrameReady,
    ) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.session_id == f.session_id) else {
            return;
        };
        let Some(shm) = tab.shm.as_mut() else {
            // Stale frame arriving after tab was backgrounded/detached.
            self.client.ack_framebuffer(&tab.session_id, f.seq);
            return;
        };
        if f.overflow {
            if let Err(e) = shm.grow(f.required_bytes) {
                self.banner_error = Some(e);
                return;
            }
            self.client.reattach_framebuffer(
                &tab.session_id,
                &shm.path_str(),
                shm.slot_bytes(),
                shm.slots(),
            );
            return;
        }
        tab.viewport_w = f.viewport_width;
        tab.viewport_h = f.viewport_height;
        tab.scroll_x = f.scroll_x;
        tab.scroll_y = f.scroll_y;
        tab.content_w = f.content_width;
        tab.content_h = f.content_height;
        tab.cursor = f.cursor;
        tab.hover_url = f.hover_url;
        if f.caret.is_some() {
            tab.caret_epoch = Instant::now();
        }
        tab.caret = f.caret;

        if let (Some(rs), Some(bytes)) = (
            rs,
            shm.frame_slice(f.offset, f.byte_length, f.width, f.height),
        ) {
            GpuSurface::upload(
                &mut tab.surface,
                rs,
                f.width as u32,
                f.height as u32,
                bytes,
            );
            let now = Instant::now();
            tab.frame_times.push_back(now);
            while let Some(&front) = tab.frame_times.front() {
                if now.duration_since(front).as_secs_f32() > 1.0 {
                    tab.frame_times.pop_front();
                } else {
                    break;
                }
            }
            tab.fps = tab.frame_times.len() as f32;
        }
        self.client.ack_framebuffer(&tab.session_id, f.seq);
    }

    fn handle_shortcuts(
        &mut self,
        ctx: &egui::Context,
        rs: Option<&eframe::egui_wgpu::RenderState>,
    ) {
        let dpr = self.effective_dpr(ctx.pixels_per_point());
        let w = (self.last_viewport_rect.width().round() as u32).max(320);
        let h = (self.last_viewport_rect.height().round() as u32).max(240);

        let mut new_tab = false;
        let mut close_active = false;
        let mut reload = false;
        let mut back = false;
        let mut forward = false;
        let mut copy = false;
        let mut paste = false;

        ctx.input_mut(|i| {
            let cmd = i.modifiers.command;
            if cmd && i.consume_key(Modifiers::COMMAND, Key::L) {
                self.focus_url = true;
                self.viewport_focused = false;
            }
            if cmd && i.consume_key(Modifiers::COMMAND, Key::T) {
                new_tab = true;
            }
            if cmd && i.consume_key(Modifiers::COMMAND, Key::W) {
                close_active = true;
            }
            if cmd && i.consume_key(Modifiers::COMMAND, Key::R) {
                reload = true;
            }
            if cmd && i.consume_key(Modifiers::COMMAND, Key::OpenBracket) {
                back = true;
            }
            if cmd && i.consume_key(Modifiers::COMMAND, Key::CloseBracket) {
                forward = true;
            }
            if self.viewport_focused && cmd && i.consume_key(Modifiers::COMMAND, Key::C) {
                copy = true;
            }
            if self.viewport_focused && cmd && i.consume_key(Modifiers::COMMAND, Key::V) {
                paste = true;
            }
        });

        if new_tab {
            self.open_new_tab("about:blank".into(), w, h, dpr);
            self.focus_url = true;
        }
        if close_active {
            self.close_tab(self.active, ctx, rs);
            return;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            if !tab.session_id.is_empty() {
                if reload {
                    self.client.reload(&tab.session_id);
                }
                if back {
                    self.client.go_back(&tab.session_id);
                }
                if forward {
                    self.client.go_forward(&tab.session_id);
                }
                if copy {
                    self.client.copy_selection(&tab.session_id);
                }
                if paste {
                    if let Some(cb) = &mut self.clipboard {
                        if let Ok(text) = cb.get_text() {
                            self.client.insert_text(&tab.session_id, &text);
                        }
                    }
                }
            }
        }
    }

    fn forward_viewport_input(
        &mut self,
        ctx: &egui::Context,
        viewport_rect: Rect,
        session_id: &str,
    ) {
        let events: Vec<Event> = ctx.input(|i| i.events.clone());
        let mods = ctx.input(|i| i.modifiers);
        let buttons_mask = ctx.input(|i| {
            let mut m: u16 = 0;
            if i.pointer.button_down(PointerButton::Primary) {
                m |= 1;
            }
            if i.pointer.button_down(PointerButton::Secondary) {
                m |= 2;
            }
            if i.pointer.button_down(PointerButton::Middle) {
                m |= 4;
            }
            m
        });
        let cdp_mods = to_cdp_modifiers(mods);

        // Coalesce high-frequency pointer moves and wheel deltas per frame so Blood's
        // single-threaded page queue never backs up on hover menus or smooth trackpad scrolls.
        let mut pending_move: Option<(f32, f32)> = None;
        let mut left_viewport = false;
        let mut wheel_dx: f32 = 0.0;
        let mut wheel_dy: f32 = 0.0;
        let mut wheel_mods: u64 = cdp_mods;

        let flush_move = |client: &BloodClient,
                          last: &mut Option<(f32, f32)>,
                          pending: &mut Option<(f32, f32)>,
                          left: &mut bool| {
            if let Some((x, y)) = pending.take() {
                *last = Some((x, y));
                *left = false;
                client.dispatch_mouse(
                    session_id,
                    "mouseMoved",
                    x,
                    y,
                    "none",
                    buttons_mask,
                    0,
                    cdp_mods,
                );
            } else if *left {
                *left = false;
                *last = None;
                client.dispatch_mouse(
                    session_id,
                    "mouseMoved",
                    -1.0,
                    -1.0,
                    "none",
                    0,
                    0,
                    cdp_mods,
                );
            }
        };

        for ev in events {
            match ev {
                Event::PointerMoved(pos) => {
                    if viewport_rect.contains(pos) {
                        let x = pos.x - viewport_rect.min.x;
                        let y = pos.y - viewport_rect.min.y;
                        pending_move = Some((x, y));
                        left_viewport = false;
                    } else if self.last_mouse_css.is_some() && buttons_mask == 0 {
                        pending_move = None;
                        left_viewport = true;
                    }
                }
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    flush_move(
                        &self.client,
                        &mut self.last_mouse_css,
                        &mut pending_move,
                        &mut left_viewport,
                    );
                    if !viewport_rect.contains(pos) {
                        if pressed {
                            self.viewport_focused = false;
                        }
                        continue;
                    }
                    let x = pos.x - viewport_rect.min.x;
                    let y = pos.y - viewport_rect.min.y;
                    self.last_mouse_css = Some((x, y));
                    if pressed {
                        self.viewport_focused = true;
                        let now = Instant::now();
                        if now.duration_since(self.last_click_at).as_millis() < 450
                            && (pos - self.last_click_pos).length() < 6.0
                        {
                            self.click_count = (self.click_count % 3) + 1;
                        } else {
                            self.click_count = 1;
                        }
                        self.last_click_at = now;
                        self.last_click_pos = pos;
                    }
                    let btn = match button {
                        PointerButton::Primary => "left",
                        PointerButton::Secondary => "right",
                        PointerButton::Middle => "middle",
                        PointerButton::Extra1 => "back",
                        PointerButton::Extra2 => "forward",
                    };
                    let btn_bit: u16 = match button {
                        PointerButton::Primary => 1,
                        PointerButton::Secondary => 2,
                        PointerButton::Middle => 4,
                        _ => 0,
                    };
                    let step_buttons = if pressed {
                        buttons_mask | btn_bit
                    } else {
                        buttons_mask & !btn_bit
                    };
                    self.client.dispatch_mouse(
                        session_id,
                        if pressed {
                            "mousePressed"
                        } else {
                            "mouseReleased"
                        },
                        x,
                        y,
                        btn,
                        step_buttons,
                        self.click_count.max(1),
                        to_cdp_modifiers(modifiers),
                    );
                }
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } => {
                    let scale = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 40.0,
                        egui::MouseWheelUnit::Page => viewport_rect.height(),
                    };
                    wheel_dx += -delta.x * scale;
                    wheel_dy += -delta.y * scale;
                    wheel_mods = to_cdp_modifiers(modifiers);
                }
                Event::Text(text) => {
                    if self.viewport_focused && self.dialog.is_none() && !mods.command && !mods.ctrl
                    {
                        self.client.insert_text(session_id, &text);
                    }
                }
                Event::Key {
                    key,
                    pressed,
                    repeat,
                    modifiers,
                    ..
                } => {
                    if !self.viewport_focused || self.dialog.is_some() {
                        continue;
                    }
                    // Let Event::Text handle printable text without Ctrl/Cmd; forward special/chord keys.
                    if let Some((k_name, code, vk, is_special)) = map_key(key) {
                        if is_special || modifiers.ctrl || modifiers.command || modifiers.alt {
                            let kind = if pressed { "rawKeyDown" } else { "keyUp" };
                            let text = if pressed && key == Key::Enter { "\r" } else { "" };
                            self.client.dispatch_key(
                                session_id,
                                if pressed && !text.is_empty() {
                                    "keyDown"
                                } else {
                                    kind
                                },
                                k_name,
                                code,
                                vk,
                                text,
                                to_cdp_modifiers(modifiers),
                                repeat,
                            );
                        }
                    }
                }
                _ => {}
            }
        }

        flush_move(
            &self.client,
            &mut self.last_mouse_css,
            &mut pending_move,
            &mut left_viewport,
        );
        if wheel_dx.abs() > 0.01 || wheel_dy.abs() > 0.01 {
            if let Some((x, y)) = self.last_mouse_css {
                self.client
                    .dispatch_wheel(session_id, x, y, wheel_dx, wheel_dy, wheel_mods);
            }
        }
    }
}

impl eframe::App for HemeApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let rs = frame.wgpu_render_state();
        self.process_engine_events(ctx, rs);
        self.refresh_rss();
        if self.tabs.is_empty() {
            return;
        }
        self.handle_shortcuts(ctx, rs);
        if self.tabs.is_empty() {
            return;
        }

        // Update OS window title to match active tab.
        let win_title = format!("{} — Heme", self.tabs[self.active].label());
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(win_title));

        // Top chrome: tab strip + toolbar.
        egui::TopBottomPanel::top("heme_chrome")
            .exact_height(72.0)
            .frame(
                egui::Frame::new()
                    .fill(ctx.style().visuals.panel_fill)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show(ctx, |ui| {
                // Row 1: Tab strip.
                let mut switch_to: Option<usize> = None;
                let mut close_idx: Option<usize> = None;
                let mut want_new_tab = false;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (idx, tab) in self.tabs.iter().enumerate() {
                        let is_active = idx == self.active;
                        let fill = if is_active {
                            ui.visuals().selection.bg_fill.linear_multiply(0.35)
                        } else {
                            ui.visuals().faint_bg_color
                        };
                        let stroke = if is_active {
                            Stroke::new(1.0_f32, ui.visuals().selection.stroke.color)
                        } else {
                            Stroke::NONE
                        };
                        egui::Frame::new()
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(8, 3))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let mut label = tab.label();
                                    if label.chars().count() > 24 {
                                        label = label.chars().take(21).collect::<String>() + "...";
                                    }
                                    if tab.loading {
                                        label = format!("* {label}");
                                    }
                                    let resp = ui.add(
                                        egui::Label::new(label)
                                            .selectable(false)
                                            .sense(Sense::click()),
                                    );
                                    if resp.clicked() {
                                        switch_to = Some(idx);
                                    }
                                    if resp.middle_clicked() {
                                        close_idx = Some(idx);
                                    }
                                    if ui.small_button("x").clicked() {
                                        close_idx = Some(idx);
                                    }
                                });
                            });
                    }
                    if ui.button("+").on_hover_text("New Tab (Cmd+T)").clicked() {
                        want_new_tab = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let scale_label = if self.hidpi { "2x" } else { "1x" };
                        if ui
                            .small_button(scale_label)
                            .on_hover_text("Toggle 1x (faster CPU paint) vs native HiDPI (2x)")
                            .clicked()
                        {
                            self.hidpi = !self.hidpi;
                        }
                        let fps = self.tabs[self.active].fps;
                        ui.weak(format!("Heme | {fps:.0} fps | {:.0} MB", self.rss_mb));
                    });
                });

                if let Some(i) = switch_to {
                    self.switch_active_tab(i, ctx);
                }
                if let Some(i) = close_idx {
                    self.close_tab(i, ctx, rs);
                    if self.tabs.is_empty() {
                        return;
                    }
                }
                if want_new_tab {
                    let dpr = self.effective_dpr(ctx.pixels_per_point());
                    let w = (self.last_viewport_rect.width().round() as u32).max(320);
                    let h = (self.last_viewport_rect.height().round() as u32).max(240);
                    self.open_new_tab("about:blank".into(), w, h, dpr);
                    self.focus_url = true;
                }

                ui.add_space(4.0);

                // Row 2: Vector nav buttons + URL bar.
                let active_sid = self.tabs[self.active].session_id.clone();
                ui.horizontal(|ui| {
                    if nav_icon_button(ui, NavIcon::Back, "Back (Cmd+[)") && !active_sid.is_empty()
                    {
                        self.client.go_back(&active_sid);
                    }
                    if nav_icon_button(ui, NavIcon::Forward, "Forward (Cmd+])")
                        && !active_sid.is_empty()
                    {
                        self.client.go_forward(&active_sid);
                    }
                    if nav_icon_button(ui, NavIcon::Reload, "Reload (Cmd+R)")
                        && !active_sid.is_empty()
                    {
                        self.client.reload(&active_sid);
                    }

                    let avail = ui.available_width();
                    let resp = ui.add_sized(
                        [avail, 26.0],
                        egui::TextEdit::singleline(&mut self.url_input)
                            .hint_text("Enter URL or search...")
                            .margin(egui::Margin::symmetric(8, 4)),
                    );
                    if self.focus_url {
                        resp.request_focus();
                        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                            let len = self.url_input.chars().count();
                            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(len),
                            )));
                            state.store(ui.ctx(), resp.id);
                        }
                        self.focus_url = false;
                    }
                    self.url_editing = resp.has_focus();
                    if resp.gained_focus() {
                        self.viewport_focused = false;
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        let target = normalize_url(&self.url_input);
                        self.url_input = target.clone();
                        self.url_editing = false;
                        self.viewport_focused = true;
                        if !active_sid.is_empty() {
                            self.client.navigate(&active_sid, &target);
                        }
                    }
                });
            });

        // Optional error banner.
        if let Some(err) = self.banner_error.clone() {
            egui::TopBottomPanel::bottom("heme_error").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::from_rgb(235, 90, 90), err);
                    if ui.small_button("Dismiss").clicked() {
                        self.banner_error = None;
                    }
                });
            });
        }

        // Main page viewport.
        let mut viewport_rect = Rect::NOTHING;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::WHITE))
            .show(ctx, |ui| {
                viewport_rect = ui.available_rect_before_wrap();
                self.last_viewport_rect = viewport_rect;
                let dpr = self.effective_dpr(ctx.pixels_per_point());
                let want_w = (viewport_rect.width().round() as u32).max(1);
                let want_h = (viewport_rect.height().round() as u32).max(1);
                let dpr_key = (dpr * 100.0).round() as u32;

                let tab = &mut self.tabs[self.active];
                if !tab.session_id.is_empty() && tab.last_sent_size != (want_w, want_h, dpr_key) {
                    tab.last_sent_size = (want_w, want_h, dpr_key);
                    self.client.resize(&tab.session_id, want_w, want_h, dpr);
                }

                // Reserve the viewport area and apply CSS/macOS cursor even while drag-selecting.
                let _resp = ui.allocate_rect(viewport_rect, Sense::hover());
                let pointer_in_vp = ctx
                    .input(|i| i.pointer.latest_pos())
                    .is_some_and(|p| viewport_rect.contains(p));
                if pointer_in_vp && self.dialog.is_none() {
                    let dragging = ctx.input(|i| i.pointer.primary_down());
                    let icon = if dragging && tab.cursor == "default" {
                        CursorIcon::Text
                    } else {
                        map_cursor(&tab.cursor)
                    };
                    ctx.set_cursor_icon(icon);
                }

                let painter = ui.painter_at(viewport_rect);
                if let Some(surf) = &tab.surface {
                    painter.image(
                        surf.id,
                        viewport_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }

                // Draw blinking caret overlay for focused `<input>` / `<textarea>` (zero CPU repaints).
                if self.viewport_focused && self.dialog.is_none() {
                    if let Some(cr) = tab.caret {
                        let elapsed_ms = tab.caret_epoch.elapsed().as_millis();
                        let visible = (elapsed_ms / 530) % 2 == 0;
                        if visible {
                            let x = viewport_rect.min.x + cr.x;
                            let y0 = viewport_rect.min.y + cr.y;
                            let y1 = y0 + cr.h.max(12.0);
                            let caret_color = if self.dark_mode {
                                Color32::from_rgb(235, 235, 240)
                            } else {
                                Color32::from_rgb(20, 20, 24)
                            };
                            painter.line_segment(
                                [Pos2::new(x, y0), Pos2::new(x, y1)],
                                Stroke::new(1.5_f32, caret_color),
                            );
                        }
                        let wait_ms = 530 - (elapsed_ms % 530) as u64;
                        ctx.request_repaint_after(std::time::Duration::from_millis(wait_ms.max(16)));
                    }
                }

                // Draw subtle overlay scrollbars (Blood's paint engine draws none).
                draw_overlay_scrollbars(&painter, viewport_rect, tab);

                // Bottom-left hover URL pill.
                if !tab.hover_url.is_empty() {
                    draw_hover_pill(&painter, viewport_rect, &tab.hover_url);
                }
            });

        // Forward pointer/wheel/key events to active tab.
        let active_sid = self.tabs[self.active].session_id.clone();
        if !active_sid.is_empty() && viewport_rect.width() > 0.0 && viewport_rect.height() > 0.0 {
            self.forward_viewport_input(ctx, viewport_rect, &active_sid);
        }

        // JS alert/confirm/prompt modal.
        if let Some(dialog) = self.dialog.clone() {
            let mut decision: Option<(bool, Option<String>)> = None;
            egui::Window::new(format!("Page {}", dialog.dialog_type))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(&dialog.message);
                    if dialog.dialog_type == "prompt" {
                        ui.text_edit_singleline(&mut self.dialog_input);
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            decision = Some((
                                true,
                                (dialog.dialog_type == "prompt").then(|| self.dialog_input.clone()),
                            ));
                        }
                        if dialog.dialog_type != "alert" && ui.button("Cancel").clicked() {
                            decision = Some((false, None));
                        }
                    });
                });
            if let Some((accept, prompt)) = decision {
                self.client
                    .handle_js_dialog(&dialog.session_id, accept, prompt.as_deref());
                self.dialog = None;
            }
        }
    }
}

fn draw_overlay_scrollbars(painter: &egui::Painter, rect: Rect, tab: &Tab) {
    let vw = tab.viewport_w.max(1.0);
    let vh = tab.viewport_h.max(1.0);
    let color = Color32::from_rgba_unmultiplied(90, 90, 90, 130);

    if tab.content_h > vh + 1.0 {
        let track_h = rect.height() - 8.0;
        let thumb_h = (track_h * (vh / tab.content_h)).clamp(24.0, track_h);
        let max_scroll = (tab.content_h - vh).max(1.0);
        let frac = (tab.scroll_y / max_scroll).clamp(0.0, 1.0);
        let y = rect.min.y + 4.0 + frac * (track_h - thumb_h);
        let bar = Rect::from_min_size(Pos2::new(rect.max.x - 9.0, y), Vec2::new(6.0, thumb_h));
        painter.rect_filled(bar, CornerRadius::same(3), color);
    }

    if tab.content_w > vw + 1.0 {
        let track_w = rect.width() - 16.0;
        let thumb_w = (track_w * (vw / tab.content_w)).clamp(24.0, track_w);
        let max_scroll = (tab.content_w - vw).max(1.0);
        let frac = (tab.scroll_x / max_scroll).clamp(0.0, 1.0);
        let x = rect.min.x + 4.0 + frac * (track_w - thumb_w);
        let bar = Rect::from_min_size(Pos2::new(x, rect.max.y - 9.0), Vec2::new(thumb_w, 6.0));
        painter.rect_filled(bar, CornerRadius::same(3), color);
    }
}

fn draw_hover_pill(painter: &egui::Painter, rect: Rect, url: &str) {
    let text = if url.chars().count() > 96 {
        url.chars().take(93).collect::<String>() + "..."
    } else {
        url.to_string()
    };
    let galley = painter.layout_no_wrap(
        text,
        egui::FontId::proportional(11.5),
        Color32::from_rgb(235, 235, 240),
    );
    let pad = Vec2::new(8.0, 4.0);
    let size = galley.size() + pad * 2.0;
    let pos = Pos2::new(rect.min.x + 6.0, rect.max.y - size.y - 6.0);
    let bg = Rect::from_min_size(pos, size);
    painter.rect_filled(
        bg,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(24, 24, 28, 220),
    );
    painter.galley(pos + pad, galley, Color32::WHITE);
}

fn normalize_url(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return "about:blank".into();
    }
    if s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("about:")
        || s.starts_with("data:")
        || s.starts_with("file://")
    {
        return s.to_string();
    }
    if !s.contains(' ') && (s.contains('.') || s.starts_with("localhost")) {
        let scheme = if s.starts_with("localhost") || s.starts_with("127.0.0.1") {
            "http://"
        } else {
            "https://"
        };
        return format!("{scheme}{s}");
    }
    let q = s.replace(' ', "+");
    format!("https://duckduckgo.com/?q={q}")
}

fn to_cdp_modifiers(m: Modifiers) -> u64 {
    let mut out = 0u64;
    if m.alt {
        out |= 1;
    }
    if m.ctrl {
        out |= 2;
    }
    if m.mac_cmd || (m.command && !m.ctrl) {
        out |= 4;
    }
    if m.shift {
        out |= 8;
    }
    out
}

fn map_cursor(name: &str) -> CursorIcon {
    match name {
        "pointer" => CursorIcon::PointingHand,
        "text" | "vertical-text" => CursorIcon::Text,
        "crosshair" => CursorIcon::Crosshair,
        "move" => CursorIcon::Move,
        "grab" => CursorIcon::Grab,
        "grabbing" => CursorIcon::Grabbing,
        "not-allowed" | "no-drop" => CursorIcon::NotAllowed,
        "wait" => CursorIcon::Wait,
        "progress" => CursorIcon::Progress,
        "help" => CursorIcon::Help,
        "ew-resize" | "col-resize" => CursorIcon::ResizeHorizontal,
        "ns-resize" | "row-resize" => CursorIcon::ResizeVertical,
        "nesw-resize" => CursorIcon::ResizeNeSw,
        "nwse-resize" => CursorIcon::ResizeNwSe,
        "zoom-in" => CursorIcon::ZoomIn,
        "zoom-out" => CursorIcon::ZoomOut,
        "copy" => CursorIcon::Copy,
        "alias" => CursorIcon::Alias,
        "none" => CursorIcon::None,
        _ => CursorIcon::Default,
    }
}

fn map_key(key: Key) -> Option<(&'static str, &'static str, u32, bool)> {
    Some(match key {
        Key::Enter => ("Enter", "Enter", 13, true),
        Key::Backspace => ("Backspace", "Backspace", 8, true),
        Key::Delete => ("Delete", "Delete", 46, true),
        Key::Tab => ("Tab", "Tab", 9, true),
        Key::Escape => ("Escape", "Escape", 27, true),
        Key::ArrowLeft => ("ArrowLeft", "ArrowLeft", 37, true),
        Key::ArrowUp => ("ArrowUp", "ArrowUp", 38, true),
        Key::ArrowRight => ("ArrowRight", "ArrowRight", 39, true),
        Key::ArrowDown => ("ArrowDown", "ArrowDown", 40, true),
        Key::Home => ("Home", "Home", 36, true),
        Key::End => ("End", "End", 35, true),
        Key::PageUp => ("PageUp", "PageUp", 33, true),
        Key::PageDown => ("PageDown", "PageDown", 34, true),
        Key::Space => (" ", "Space", 32, false),
        Key::A => ("a", "KeyA", 65, false),
        Key::C => ("c", "KeyC", 67, false),
        Key::V => ("v", "KeyV", 86, false),
        Key::X => ("x", "KeyX", 88, false),
        Key::Z => ("z", "KeyZ", 90, false),
        _ => return None,
    })
}

#[derive(Copy, Clone)]
enum NavIcon {
    Back,
    Forward,
    Reload,
}

fn nav_icon_button(ui: &mut egui::Ui, icon: NavIcon, tooltip: &str) -> bool {
    let size = Vec2::new(26.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let visuals = ui.style().interact(&resp);
    let painter = ui.painter();
    if resp.hovered() || resp.is_pointer_button_down_on() {
        painter.rect_filled(rect, CornerRadius::same(5), visuals.bg_fill);
    }
    let stroke = Stroke::new(1.75_f32, visuals.fg_stroke.color);
    let c = rect.center();
    match icon {
        NavIcon::Back => {
            painter.line_segment([Pos2::new(c.x + 5.0, c.y), Pos2::new(c.x - 5.0, c.y)], stroke);
            painter.line_segment(
                [Pos2::new(c.x - 1.0, c.y - 4.5), Pos2::new(c.x - 5.5, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - 1.0, c.y + 4.5), Pos2::new(c.x - 5.5, c.y)],
                stroke,
            );
        }
        NavIcon::Forward => {
            painter.line_segment([Pos2::new(c.x - 5.0, c.y), Pos2::new(c.x + 5.0, c.y)], stroke);
            painter.line_segment(
                [Pos2::new(c.x + 1.0, c.y - 4.5), Pos2::new(c.x + 5.5, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + 1.0, c.y + 4.5), Pos2::new(c.x + 5.5, c.y)],
                stroke,
            );
        }
        NavIcon::Reload => {
            let r = 5.5_f32;
            let steps = 14;
            let start = -0.3_f32;
            let end = std::f32::consts::TAU - 1.1;
            let pts: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let a = start + (end - start) * (i as f32 / steps as f32);
                    Pos2::new(c.x + r * a.cos(), c.y + r * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(pts, stroke));
            let tip = Pos2::new(c.x + r * start.cos(), c.y + r * start.sin());
            painter.line_segment([tip, Pos2::new(tip.x - 3.5, tip.y - 1.5)], stroke);
            painter.line_segment([tip, Pos2::new(tip.x + 1.0, tip.y - 4.0)], stroke);
        }
    }
    resp.on_hover_text(tooltip).clicked()
}

fn heme_icon() -> egui::IconData {
    let size: usize = 128;
    let mut rgba = vec![0u8; size * size * 4];
    let half = size as f32 * 0.5;
    let r_box = size as f32 * 0.44;
    let corner = size as f32 * 0.11;

    for y in 0..size {
        for x in 0..size {
            let px = (x as f32 + 0.5) - half;
            let py = (y as f32 + 0.5) - half;
            // Signed distance to macOS-style rounded square.
            let qx = px.abs() - (r_box - corner);
            let qy = py.abs() - (r_box - corner);
            let sd = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner;
            let alpha = (0.5 - sd).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            // Deep crimson vertical gradient with subtle top highlight.
            let t = ((py + r_box) / (2.0 * r_box)).clamp(0.0, 1.0);
            let mut r = 205.0 - 75.0 * t;
            let mut g = 28.0 - 16.0 * t;
            let mut b = 42.0 - 14.0 * t;

            // Crisp bold 'H' glyph centered inside the squircle.
            let in_left = px >= -24.0 && px <= -11.0 && py >= -28.0 && py <= 28.0;
            let in_right = px >= 11.0 && px <= 24.0 && py >= -28.0 && py <= 28.0;
            let in_bar = px >= -11.0 && px <= 11.0 && py >= -6.5 && py <= 6.5;
            if in_left || in_right || in_bar {
                r = 250.0;
                g = 246.0;
                b = 247.0;
            }

            let i = (y * size + x) * 4;
            rgba[i] = r.round() as u8;
            rgba[i + 1] = g.round() as u8;
            rgba[i + 2] = b.round() as u8;
            rgba[i + 3] = (alpha * 255.0).round() as u8;
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

fn measure_tree_rss_mb(self_pid: u32, blood_pid: u32) -> f32 {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss="])
        .output()
    else {
        return 0.0;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut rows: Vec<(u32, u32, u64)> = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if let (Some(p), Some(pp), Some(r)) = (it.next(), it.next(), it.next()) {
            if let (Ok(pid), Ok(ppid), Ok(rss)) = (p.parse(), pp.parse(), r.parse()) {
                rows.push((pid, ppid, rss));
            }
        }
    }
    let mut wanted = vec![self_pid, blood_pid];
    // Include grandchildren (Blood's page worker processes).
    let mut changed = true;
    while changed {
        changed = false;
        for &(pid, ppid, _) in &rows {
            if wanted.contains(&ppid) && !wanted.contains(&pid) {
                wanted.push(pid);
                changed = true;
            }
        }
    }
    let kb: u64 = rows
        .iter()
        .filter(|&&(pid, _, _)| wanted.contains(&pid))
        .map(|&(_, _, rss)| rss)
        .sum();
    kb as f32 / 1024.0
}
