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

use crate::cdp::{
    BloodClient, CaretRect, ConsoleEntry, ConsoleLevel, EngineEvent, FrameReady, JsDialog,
};
use crate::framebuffer::{ShmFramebuffer, DEFAULT_SLOTS};

const HOME_URL: &str = "https://example.com";
const MAX_CONSOLE_ENTRIES: usize = 500;

fn url_input_id() -> egui::Id {
    egui::Id::new("heme_url_input")
}

#[derive(Clone)]
struct ContextMenuState {
    pos: Pos2,
    hover_url: String,
}

fn main() -> eframe::Result<()> {
    let (start_url, bin_override) = parse_args();
    let binary = find_blood_binary(bin_override);

    let wgpu_setup = eframe::egui_wgpu::WgpuSetupCreateNew {
        power_preference: wgpu::PowerPreference::LowPower,
        device_descriptor: Arc::new(|adapter| {
            let base_limits = if adapter.get_info().backend == wgpu::Backend::Gl {
                wgpu::Limits::downlevel_webgl2_defaults()
            } else {
                wgpu::Limits::default()
            };
            wgpu::DeviceDescriptor {
                label: Some("heme wgpu device"),
                required_features: wgpu::Features::default(),
                required_limits: wgpu::Limits {
                    max_texture_dimension_2d: cdp::MAX_FRAME_EDGE,
                    ..base_limits
                },
                memory_hints: wgpu::MemoryHints::MemoryUsage,
            }
        }),
        ..Default::default()
    };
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
        eprintln!(
            "heme: HEME_BLOOD_BIN={} does not exist; ignoring it",
            pb.display()
        );
    }
    // Only paths relative to this executable: the working directory may hold anyone's files.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidates = [
                dir.join("blood-browser"),
                // A cargo build inside the repository: apps/heme/target/<profile>/heme.
                dir.join("../../../../stage/bin/blood-browser"),
            ];
            for c in candidates {
                if c.exists() {
                    return c;
                }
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
                    rs.renderer.write().update_egui_texture_from_wgpu_texture(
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
    crashed: bool,
    shm: Option<ShmFramebuffer>,
    /// The engine's backing file for `shm`, removed here only if the engine dies without doing so.
    shm_path: Option<PathBuf>,
    shm_pending: bool,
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
    caret_dark: bool,
    caret_epoch: Instant,
    frame_times: VecDeque<Instant>,
    fps: f32,
    console: VecDeque<ConsoleEntry>,
    console_errors: usize,
    /// The URL last reopened after a failed navigation; it is not reopened twice.
    retried_url: Option<String>,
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
    binary: PathBuf,
    data_dir: PathBuf,
    /// The engine process exited; the next navigation or reload starts a new one.
    engine_dead: bool,
    window_title: String,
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
    /// Dialogs raised while another one is showing; each page waits for its answer.
    dialog_queue: VecDeque<JsDialog>,
    dialog_input: String,
    /// Buttons whose press the page received, so that it also gets the release.
    held_buttons: u16,
    /// The last click or key press sent to a page; a pop-up needs a recent one.
    last_user_gesture: Option<Instant>,
    /// The tab the strip last scrolled into view.
    strip_active_id: u64,
    banner_error: Option<String>,
    clipboard: Option<arboard::Clipboard>,
    last_viewport_rect: Rect,
    dark_mode: bool,
    hidpi: bool,
    rss_mb: f32,
    rss_checked_at: Instant,
    context_menu: Option<ContextMenuState>,
    show_console: bool,
    console_input: String,
    console_editing: bool,
    focus_console: bool,
}

impl HemeApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        binary: PathBuf,
        start_url: String,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let dark_mode = cc.egui_ctx.style().visuals.dark_mode;
        let data_dir = profile_dir();
        let client =
            BloodClient::launch(binary.clone(), Some(data_dir.clone()), cc.egui_ctx.clone())?;
        let mut app = Self {
            client,
            binary,
            data_dir,
            engine_dead: false,
            window_title: String::new(),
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
            dialog_queue: VecDeque::new(),
            dialog_input: String::new(),
            held_buttons: 0,
            last_user_gesture: None,
            strip_active_id: 0,
            banner_error: None,
            clipboard: arboard::Clipboard::new().ok(),
            last_viewport_rect: Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 780.0)),
            dark_mode,
            hidpi: true,
            rss_mb: 0.0,
            rss_checked_at: Instant::now() - std::time::Duration::from_secs(10),
            context_menu: None,
            show_console: false,
            console_input: String::new(),
            console_editing: false,
            focus_console: false,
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
            if !tab.session_id.is_empty() && (tab.shm.is_some() || tab.shm_pending) {
                self.client.detach_framebuffer(&tab.session_id);
            }
            tab.shm = None;
            tab.shm_pending = false;
        }
    }

    fn ensure_active_shm(&mut self, ctx: &egui::Context) {
        let dpr = self.effective_dpr(ctx.pixels_per_point());
        let w = (self.last_viewport_rect.width().round() as u32).max(320);
        let h = (self.last_viewport_rect.height().round() as u32).max(240);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.shm.is_some() || tab.shm_pending || tab.session_id.is_empty() {
            return;
        }
        let slot_bytes = ShmFramebuffer::slot_bytes_for_viewport(w, h, dpr);
        tab.shm_pending = true;
        self.client
            .reattach_framebuffer(&tab.session_id, slot_bytes, DEFAULT_SLOTS);
    }

    fn sync_url_bar_from_active(&mut self, ctx: &egui::Context) {
        if let Some(tab) = self.tabs.get(self.active) {
            self.url_input = tab.url.clone();
        }
        self.url_editing = false;
        self.focus_url = false;
        self.viewport_focused = !self.console_editing;
        ctx.memory_mut(|m| m.surrender_focus(url_input_id()));
    }

    fn respawn_tab(&mut self, idx: usize, url: String, ctx: &egui::Context) {
        let dpr = self.effective_dpr(ctx.pixels_per_point());
        let w = (self.last_viewport_rect.width().round() as u32).max(320);
        let h = (self.last_viewport_rect.height().round() as u32).max(240);
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        let old_tid = std::mem::take(&mut tab.target_id);
        let old_sid = std::mem::take(&mut tab.session_id);
        if !old_tid.is_empty() {
            self.client.close_tab(old_sid, old_tid);
        }
        let slot_bytes = ShmFramebuffer::slot_bytes_for_viewport(w, h, dpr);
        self.client.create_tab(
            tab.id,
            url.clone(),
            slot_bytes,
            DEFAULT_SLOTS,
            w,
            h,
            dpr,
            self.dark_mode,
        );
        tab.url = url.clone();
        tab.title.clear();
        tab.loading = true;
        tab.crashed = false;
        tab.shm = None;
        tab.shm_pending = true;
        tab.caret = None;
        tab.hover_url.clear();
        tab.cursor = "default".into();
        tab.last_sent_size = (w, h, (dpr * 100.0).round() as u32);
        if idx == self.active {
            self.url_input = url;
            self.banner_error = None;
        }
    }

    /// Start a new engine after the old one exited, and reopen the background tabs in it.
    /// The caller reopens the active tab. False when the engine cannot be started.
    fn revive_engine(&mut self, ctx: &egui::Context) -> bool {
        if !self.engine_dead {
            return true;
        }
        match BloodClient::launch(
            self.binary.clone(),
            Some(self.data_dir.clone()),
            ctx.clone(),
        ) {
            Ok(client) => self.client = client,
            Err(e) => {
                self.banner_error = Some(format!("Could not restart the browser engine: {e}"));
                return false;
            }
        }
        self.engine_dead = false;
        for idx in 0..self.tabs.len() {
            if idx != self.active {
                let url = self.tabs[idx].url.clone();
                self.respawn_tab(idx, url, ctx);
            }
        }
        true
    }

    fn mark_engine_exited(&mut self) {
        self.engine_dead = true;
        self.dialog = None;
        self.dialog_queue.clear();
        self.held_buttons = 0;
        self.context_menu = None;
        for tab in &mut self.tabs {
            tab.crashed = true;
            tab.loading = false;
            tab.session_id.clear();
            tab.target_id.clear();
            tab.shm = None;
            if let Some(path) = tab.shm_path.take() {
                remove_orphaned_framebuffer(&path);
            }
            tab.shm_pending = false;
            tab.caret = None;
            tab.hover_url.clear();
            tab.cursor = "default".into();
        }
        self.banner_error =
            Some("The browser engine stopped — press Reload or enter a URL to restart it.".into());
    }

    fn navigate_active(&mut self, target: String, ctx: &egui::Context) {
        if !self.revive_engine(ctx) {
            return;
        }
        self.banner_error = None;
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.retried_url = None;
        if tab.crashed || tab.session_id.is_empty() {
            self.respawn_tab(self.active, target, ctx);
        } else {
            tab.loading = true;
            let sid = tab.session_id.clone();
            self.client.navigate(&sid, &target);
        }
    }

    fn reload_active(&mut self, ctx: &egui::Context) {
        if !self.revive_engine(ctx) {
            return;
        }
        self.banner_error = None;
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        tab.retried_url = None;
        if tab.crashed || tab.session_id.is_empty() {
            let url = tab.url.clone();
            self.respawn_tab(self.active, url, ctx);
        } else {
            let sid = tab.session_id.clone();
            self.client.reload(&sid);
            // A page surface that failed to attach is asked for again.
            self.ensure_active_shm(ctx);
        }
    }

    fn switch_active_tab(&mut self, new_idx: usize, ctx: &egui::Context) {
        if new_idx >= self.tabs.len() || new_idx == self.active {
            return;
        }
        let old = self.active;
        self.detach_tab_shm(old);
        self.held_buttons = 0;
        self.active = new_idx;
        self.sync_url_bar_from_active(ctx);
        self.ensure_active_shm(ctx);
    }

    fn open_new_tab(&mut self, url: String, w: u32, h: u32, dpr: f32) {
        if self.engine_dead {
            self.banner_error =
                Some("The browser engine stopped — press Reload to restart it first.".into());
            return;
        }
        if !self.tabs.is_empty() {
            let old = self.active;
            self.detach_tab_shm(old);
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let slot_bytes = ShmFramebuffer::slot_bytes_for_viewport(w, h, dpr);
        self.client.create_tab(
            id,
            url.clone(),
            slot_bytes,
            DEFAULT_SLOTS,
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
            // A blank tab is never navigated, so nothing would clear the flag.
            loading: url != "about:blank",
            crashed: false,
            shm: None,
            shm_path: None,
            shm_pending: true,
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
            caret_dark: true,
            caret_epoch: Instant::now(),
            frame_times: VecDeque::with_capacity(64),
            fps: 0.0,
            console: VecDeque::with_capacity(64),
            console_errors: 0,
            retried_url: None,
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
        let slot_bytes = ShmFramebuffer::slot_bytes_for_viewport(w, h, dpr);
        self.client.attach_existing_target(
            id,
            target_id.clone(),
            slot_bytes,
            DEFAULT_SLOTS,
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
            // A pop-up may have finished loading before Heme attached.
            loading: false,
            crashed: false,
            shm: None,
            shm_path: None,
            shm_pending: true,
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
            caret_dark: true,
            caret_epoch: Instant::now(),
            frame_times: VecDeque::with_capacity(64),
            fps: 0.0,
            console: VecDeque::with_capacity(64),
            console_errors: 0,
            retried_url: None,
        });
        self.active = self.tabs.len() - 1;
        if !self.url_editing {
            self.url_input = url;
        }
    }

    fn show_dialog(&mut self, d: JsDialog) {
        self.dialog_input = d.default_prompt.clone();
        self.dialog = Some(d);
    }

    fn next_dialog(&mut self) {
        if self.dialog.is_none() {
            if let Some(d) = self.dialog_queue.pop_front() {
                self.show_dialog(d);
            }
        }
    }

    /// Forget the dialogs of a page that is gone.
    fn drop_dialogs_for(&mut self, session_id: &str) {
        self.dialog_queue.retain(|d| d.session_id != session_id);
        if self
            .dialog
            .as_ref()
            .is_some_and(|d| d.session_id == session_id)
        {
            self.dialog = None;
        }
        self.next_dialog();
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
        self.drop_dialogs_for(&tab.session_id);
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
        if index < self.active {
            // The active tab moved one place left; it keeps its framebuffer.
            self.active -= 1;
            return;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        self.sync_url_bar_from_active(ctx);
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
                        let stale = std::mem::replace(&mut tab.target_id, target_id);
                        let stale_session =
                            std::mem::replace(&mut tab.session_id, session_id.clone());
                        if !stale.is_empty() && stale != tab.target_id {
                            // The tab was reopened while an earlier open was still under way.
                            self.client.close_tab(stale_session, stale);
                        }
                        tab.crashed = false;
                        // If the user switched away before attach finished, release shm immediately.
                        if idx != self.active {
                            self.client.detach_framebuffer(&session_id);
                            tab.shm = None;
                            tab.shm_pending = false;
                        }
                    } else {
                        // The tab was closed before its page existed.
                        self.client.close_tab(session_id, target_id);
                    }
                }
                EngineEvent::FramebufferAttached {
                    session_id,
                    path,
                    slot_bytes,
                    slots,
                } => {
                    if let Some((idx, tab)) = self
                        .tabs
                        .iter_mut()
                        .enumerate()
                        .find(|(_, t)| t.session_id == session_id)
                    {
                        tab.shm_pending = false;
                        if idx != self.active {
                            self.client.detach_framebuffer(&session_id);
                            tab.shm = None;
                        } else {
                            match ShmFramebuffer::open_read_only(&path, slots, slot_bytes) {
                                Ok(shm) => {
                                    tab.shm = Some(shm);
                                    tab.shm_path = Some(PathBuf::from(&path));
                                }
                                Err(e) => self.banner_error = Some(e),
                            }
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
                        tab.crashed = false;
                        if idx == self.active && !self.url_editing {
                            self.url_input = url;
                        }
                    }
                }
                EngineEvent::NavigationFailed {
                    session_id,
                    url,
                    error,
                } => {
                    if let Some((idx, tab)) = self
                        .tabs
                        .iter_mut()
                        .enumerate()
                        .find(|(_, t)| t.session_id == session_id)
                    {
                        tab.loading = false;
                        if idx == self.active {
                            self.banner_error = Some(format!("Failed to load {url}: {error}"));
                        }
                    }
                }
                EngineEvent::TargetCrashed {
                    session_id,
                    retry_url,
                } => {
                    self.drop_dialogs_for(&session_id);
                    if let Some(idx) = self.tabs.iter().position(|t| t.session_id == session_id) {
                        // One reopen per URL: an error that repeats must not loop.
                        let retry = retry_url
                            .filter(|u| self.tabs[idx].retried_url.as_deref() != Some(u.as_str()));
                        if let Some(url) = retry {
                            self.tabs[idx].retried_url = Some(url.clone());
                            self.respawn_tab(idx, url, ctx);
                        } else {
                            let tab = &mut self.tabs[idx];
                            tab.crashed = true;
                            tab.loading = false;
                            tab.session_id.clear();
                            tab.shm = None;
                            tab.shm_pending = false;
                            tab.caret = None;
                            if idx == self.active {
                                self.banner_error = Some(
                                    "This page crashed — press Reload or enter a new URL to recover."
                                        .into(),
                                );
                            }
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
                EngineEvent::ConsoleLog {
                    session_id,
                    mut entry,
                } => {
                    if let std::borrow::Cow::Owned(short) = clip_text(&entry.text, MAX_SHOWN_CHARS)
                    {
                        entry.text = short;
                    }
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.session_id == session_id) {
                        if entry.level == ConsoleLevel::Error {
                            tab.console_errors = tab.console_errors.saturating_add(1);
                        }
                        if tab.console.len() >= MAX_CONSOLE_ENTRIES {
                            if let Some(old) = tab.console.pop_front() {
                                if old.level == ConsoleLevel::Error {
                                    tab.console_errors = tab.console_errors.saturating_sub(1);
                                }
                            }
                        }
                        tab.console.push_back(entry);
                    }
                }
                EngineEvent::JsDialog(mut d) => {
                    d.message = clip_text(&d.message, MAX_SHOWN_CHARS).into_owned();
                    if self.dialog.is_some() {
                        self.dialog_queue.push_back(d);
                    } else {
                        self.show_dialog(d);
                    }
                }
                EngineEvent::PopupCreated {
                    target_id,
                    url,
                    title,
                } => {
                    let user_opened = self
                        .last_user_gesture
                        .is_some_and(|t| t.elapsed() < POPUP_GRACE);
                    if user_opened && self.tabs.len() < MAX_TABS {
                        // One pop-up per click or key press.
                        self.last_user_gesture = None;
                        self.attach_popup_tab(target_id, url, title, dpr);
                    } else {
                        self.client.close_tab(String::new(), target_id);
                        self.banner_error =
                            Some(format!("Blocked a pop-up: {}", clip_text(&url, 120)));
                    }
                }
                EngineEvent::TabFailed { tab_id, error } => {
                    if let Some((idx, tab)) = self
                        .tabs
                        .iter_mut()
                        .enumerate()
                        .find(|(_, t)| t.id == tab_id)
                    {
                        tab.crashed = true;
                        tab.loading = false;
                        tab.shm = None;
                        tab.shm_pending = false;
                        if idx == self.active {
                            self.banner_error = Some(format!(
                                "Could not open the tab: {error} — press Reload to try again."
                            ));
                        }
                    }
                }
                EngineEvent::FramebufferFailed { session_id, error } => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.session_id == session_id) {
                        tab.shm_pending = false;
                        self.banner_error = Some(format!(
                            "Could not attach the page surface: {error} — press Reload to try again."
                        ));
                    }
                }
                EngineEvent::TargetClosed { target_id } => {
                    if let Some(idx) = self.tabs.iter().position(|t| t.target_id == target_id) {
                        let removed = self.tabs.remove(idx);
                        if let (Some(surf), Some(rs)) = (removed.surface, rs) {
                            rs.renderer.write().free_texture(&surf.id);
                        }
                        self.drop_dialogs_for(&removed.session_id);
                        if self.tabs.is_empty() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        } else if idx < self.active {
                            self.active -= 1;
                        } else {
                            if self.active >= self.tabs.len() {
                                self.active = self.tabs.len() - 1;
                            }
                            self.sync_url_bar_from_active(ctx);
                            self.ensure_active_shm(ctx);
                        }
                    }
                }
                EngineEvent::EngineExited => self.mark_engine_exited(),
                EngineEvent::Error(msg) => {
                    self.banner_error = Some(msg);
                }
            }
        }
    }

    fn handle_frame_ready(&mut self, rs: Option<&eframe::egui_wgpu::RenderState>, f: FrameReady) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.session_id == f.session_id) else {
            return;
        };
        let Some(shm) = tab.shm.as_mut() else {
            // Stale frame arriving after tab was backgrounded/detached.
            self.client.ack_framebuffer(&tab.session_id, f.seq);
            return;
        };
        if f.overflow {
            if !tab.shm_pending {
                let next_slot = shm.next_slot_bytes(f.required_bytes);
                let slots = shm.slots();
                tab.shm_pending = true;
                self.client
                    .reattach_framebuffer(&tab.session_id, next_slot, slots);
            }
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

        // A texture past the device limit is a fatal wgpu validation error.
        let rs = rs.filter(|rs| {
            let max_edge = rs.device.limits().max_texture_dimension_2d as usize;
            f.width <= max_edge && f.height <= max_edge
        });
        if let (Some(rs), Some(bytes)) = (
            rs,
            shm.frame_slice(f.offset, f.byte_length, f.width, f.height),
        ) {
            if let Some(cr) = f.caret {
                let dpr = f.device_scale_factor.max(1.0);
                let px = ((cr.x * dpr).round() as isize)
                    .clamp(0, f.width.saturating_sub(1) as isize) as usize;
                let py = (((cr.y + cr.h * 0.5) * dpr).round() as isize)
                    .clamp(0, f.height.saturating_sub(1) as isize)
                    as usize;
                let off = (py * f.width + px) * 4;
                if off + 2 < bytes.len() {
                    let luma = (bytes[off] as u32 * 299
                        + bytes[off + 1] as u32 * 587
                        + bytes[off + 2] as u32 * 114)
                        / 1000;
                    tab.caret_dark = luma > 128;
                }
            }
            GpuSurface::upload(&mut tab.surface, rs, f.width as u32, f.height as u32, bytes);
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
        let mut switch_digit: Option<usize> = None;
        let mut toggle_console = false;

        ctx.input_mut(|i| {
            let cmd = i.modifiers.command;
            if self.context_menu.is_some() && i.consume_key(Modifiers::NONE, Key::Escape) {
                self.context_menu = None;
            }
            if cmd
                && (i.modifiers.alt || i.modifiers.shift)
                && i.consume_key(
                    if i.modifiers.alt {
                        Modifiers::COMMAND | Modifiers::ALT
                    } else {
                        Modifiers::COMMAND | Modifiers::SHIFT
                    },
                    Key::I,
                )
            {
                toggle_console = true;
            }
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
            if cmd {
                let digit_keys = [
                    Key::Num1,
                    Key::Num2,
                    Key::Num3,
                    Key::Num4,
                    Key::Num5,
                    Key::Num6,
                    Key::Num7,
                    Key::Num8,
                    Key::Num9,
                ];
                for (idx, dk) in digit_keys.into_iter().enumerate() {
                    if i.consume_key(Modifiers::COMMAND, dk) {
                        switch_digit = Some(idx);
                        break;
                    }
                }
            }
        });

        if toggle_console {
            self.show_console = !self.show_console;
            if self.show_console {
                self.focus_console = true;
                self.viewport_focused = false;
            } else {
                self.console_editing = false;
                self.viewport_focused = true;
            }
        }

        if let Some(idx) = switch_digit {
            let target = if idx == 8 && self.tabs.len() > 9 {
                self.tabs.len() - 1
            } else {
                idx
            };
            if target < self.tabs.len() {
                self.switch_active_tab(target, ctx);
            }
        }

        if new_tab {
            self.open_new_tab("about:blank".into(), w, h, dpr);
            self.focus_url = true;
            self.viewport_focused = false;
        }
        if close_active {
            self.close_tab(self.active, ctx, rs);
            return;
        }
        if reload {
            self.reload_active(ctx);
        }
        if let Some(tab) = self.tabs.get(self.active) {
            if !tab.session_id.is_empty() {
                if back {
                    self.client.go_back(&tab.session_id);
                }
                if forward {
                    self.client.go_forward(&tab.session_id);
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
                client.dispatch_mouse(session_id, "mouseMoved", -1.0, -1.0, "none", 0, 0, cdp_mods);
            }
        };

        for ev in events {
            match ev {
                Event::PointerGone => {
                    if self.last_mouse_css.is_some() && buttons_mask == 0 {
                        pending_move = None;
                        left_viewport = true;
                    }
                }
                Event::PointerMoved(pos) => {
                    // A drag that leaves the page keeps reporting, held at the edge.
                    if viewport_rect.contains(pos) || self.held_buttons != 0 {
                        let x = (pos.x - viewport_rect.min.x).clamp(0.0, viewport_rect.width());
                        let y = (pos.y - viewport_rect.min.y).clamp(0.0, viewport_rect.height());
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
                    let btn_bit: u16 = match button {
                        PointerButton::Primary => 1,
                        PointerButton::Secondary => 2,
                        PointerButton::Middle => 4,
                        PointerButton::Extra1 => 8,
                        PointerButton::Extra2 => 16,
                    };
                    let inside = viewport_rect.contains(pos);
                    if pressed {
                        if !inside {
                            self.viewport_focused = false;
                            continue;
                        }
                        // A click on a dialog must not reach the page under it.
                        if self.dialog.is_some() {
                            continue;
                        }
                    } else if self.held_buttons & btn_bit == 0 {
                        // The page never saw this button go down.
                        continue;
                    }
                    if button == PointerButton::Secondary {
                        if pressed {
                            let hover_url = self
                                .tabs
                                .get(self.active)
                                .map(|t| t.hover_url.clone())
                                .unwrap_or_default();
                            self.context_menu = Some(ContextMenuState { pos, hover_url });
                            self.viewport_focused = false;
                        }
                        continue;
                    }
                    let x = (pos.x - viewport_rect.min.x).clamp(0.0, viewport_rect.width());
                    let y = (pos.y - viewport_rect.min.y).clamp(0.0, viewport_rect.height());
                    self.last_mouse_css = Some((x, y));
                    if pressed {
                        self.held_buttons |= btn_bit;
                    } else {
                        self.held_buttons &= !btn_bit;
                    }
                    if pressed {
                        self.last_user_gesture = Some(Instant::now());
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
                // The windowing layer turns Cmd/Ctrl+C, X and V into these; no key event follows.
                Event::Copy if self.viewport_focused && self.dialog.is_none() => {
                    self.client.copy_selection(session_id, false);
                }
                Event::Cut if self.viewport_focused && self.dialog.is_none() => {
                    self.client.copy_selection(session_id, true);
                }
                Event::Paste(text) if self.viewport_focused && self.dialog.is_none() => {
                    self.client.insert_text(session_id, &text);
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
                    // Every key reaches the page as keydown/keyup; the text of a printable
                    // key follows separately as Event::Text.
                    if let Some((k_name, code, vk)) = map_key(key, modifiers.shift) {
                        if pressed {
                            self.last_user_gesture = Some(Instant::now());
                        }
                        let kind = if pressed { "rawKeyDown" } else { "keyUp" };
                        let text = if pressed && key == Key::Enter {
                            "\r"
                        } else {
                            ""
                        };
                        self.client.dispatch_key(
                            session_id,
                            if pressed && !text.is_empty() {
                                "keyDown"
                            } else {
                                kind
                            },
                            &k_name,
                            code,
                            vk,
                            text,
                            to_cdp_modifiers(modifiers),
                            repeat,
                        );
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
        // A viewport command forces a repaint, so send the title only when it changes.
        let win_title = format!("{} — Heme", clip_text(&self.tabs[self.active].label(), 120));
        if win_title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(win_title.clone()));
            self.window_title = win_title;
        }

        // Keep palette synchronized with live OS theme.
        self.dark_mode = ctx.style().visuals.dark_mode;
        let pal = ChromePalette::for_mode(self.dark_mode);

        // Top chrome: dedicated recessed tab strip + elevated toolbar/omnibox.
        egui::TopBottomPanel::top("heme_tabstrip")
            .exact_height(36.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal.tab_strip_bg)
                    .inner_margin(egui::Margin {
                        left: 10,
                        right: 10,
                        top: 6,
                        bottom: 0,
                    }),
            )
            .show(ctx, |ui| {
                let mut switch_to: Option<usize> = None;
                let mut close_idx: Option<usize> = None;
                let mut want_new_tab = false;

                let hud_reserve = 178.0_f32;
                let plus_reserve = 32.0_f32;
                let tab_area_w = (ui.available_width() - hud_reserve - plus_reserve).max(96.0);
                let tab_count = self.tabs.len().max(1) as f32;
                let tab_w = ((tab_area_w - (tab_count - 1.0) * 2.0) / tab_count).clamp(84.0, 210.0);

                let active_id = self.tabs[self.active].id;
                let reveal_active = active_id != self.strip_active_id;
                self.strip_active_id = active_id;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    // More tabs than fit scroll sideways; the strip's other buttons stay put.
                    egui::ScrollArea::horizontal()
                        .id_salt("heme_tabs")
                        .max_width(tab_area_w)
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                for (idx, tab) in self.tabs.iter().enumerate() {
                                    let is_active = idx == self.active;
                                    let show_sep =
                                        idx > 0 && !is_active && (idx - 1) != self.active;
                                    let at = ui.cursor().min;
                                    let action = draw_tab_item(
                                        ui,
                                        &pal,
                                        tab,
                                        tab_w,
                                        is_active,
                                        show_sep,
                                        ctx.input(|i| i.time),
                                    );
                                    if is_active && reveal_active {
                                        ui.scroll_to_rect(
                                            Rect::from_min_size(at, Vec2::new(tab_w, 30.0)),
                                            None,
                                        );
                                    }
                                    match action {
                                        TabAction::Select => switch_to = Some(idx),
                                        TabAction::Close => close_idx = Some(idx),
                                        TabAction::None => {}
                                    }
                                }
                            });
                        });

                    ui.add_space(4.0);
                    if new_tab_button(ui, &pal) {
                        want_new_tab = true;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if scale_pill_button(ui, &pal, self.hidpi) {
                            self.hidpi = !self.hidpi;
                        }
                        let fps = self.tabs[self.active].fps;
                        draw_metrics_pill(ui, &pal, fps, self.rss_mb);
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
                    self.viewport_focused = false;
                }
            });

        if self.tabs.is_empty() {
            return;
        }

        let mut url_just_submitted = false;
        let mut pending_nav_url: Option<String> = None;
        let mut want_reload = false;
        let mut want_toggle_console = false;

        egui::TopBottomPanel::top("heme_toolbar")
            .exact_height(44.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(pal.toolbar_bg)
                    .inner_margin(egui::Margin::symmetric(10, 7)),
            )
            .show(ctx, |ui| {
                let active_sid = self.tabs[self.active].session_id.clone();
                let active_loading = self.tabs[self.active].loading;
                let active_url = self.tabs[self.active].url.clone();
                let active_errors = self.tabs[self.active].console_errors;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if nav_icon_button(ui, &pal, NavIcon::Back, "Back (Cmd+[)")
                        && !active_sid.is_empty()
                    {
                        self.client.go_back(&active_sid);
                    }
                    if nav_icon_button(ui, &pal, NavIcon::Forward, "Forward (Cmd+])")
                        && !active_sid.is_empty()
                    {
                        self.client.go_forward(&active_sid);
                    }
                    if nav_icon_button(
                        ui,
                        &pal,
                        if active_loading {
                            NavIcon::Loading
                        } else {
                            NavIcon::Reload
                        },
                        "Reload (Cmd+R)",
                    ) {
                        want_reload = true;
                    }

                    ui.add_space(4.0);

                    // Pill-shaped omnibox with scheme indicator and crimson focus ring.
                    let console_btn_reserve = 34.0_f32;
                    let avail = (ui.available_width() - console_btn_reserve).max(120.0);
                    let pill_stroke = if self.url_editing {
                        Stroke::new(1.5_f32, pal.accent)
                    } else {
                        Stroke::new(1.0_f32, pal.omnibox_border)
                    };
                    let pill_fill = if self.url_editing {
                        pal.omnibox_focus_bg
                    } else {
                        pal.omnibox_bg
                    };
                    egui::Frame::new()
                        .fill(pill_fill)
                        .stroke(pill_stroke)
                        .corner_radius(CornerRadius::same(15))
                        .inner_margin(egui::Margin {
                            left: 10,
                            right: 10,
                            top: 4,
                            bottom: 4,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width((avail - 22.0).max(80.0));
                            ui.set_height(22.0);
                            ui.horizontal_centered(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                draw_scheme_icon(ui, &pal, &self.url_input);
                                let edit_w = ui.available_width().max(60.0);
                                let resp = ui.add_sized(
                                    [edit_w, 20.0],
                                    egui::TextEdit::singleline(&mut self.url_input)
                                        .id(url_input_id())
                                        .frame(false)
                                        .font(egui::FontId::proportional(13.0))
                                        .text_color(pal.text_primary)
                                        .hint_text("Search or enter website name"),
                                );
                                if self.focus_url {
                                    resp.request_focus();
                                    if let Some(mut state) =
                                        egui::TextEdit::load_state(ui.ctx(), resp.id)
                                    {
                                        let len = self.url_input.chars().count();
                                        state.cursor.set_char_range(Some(
                                            egui::text::CCursorRange::two(
                                                egui::text::CCursor::new(0),
                                                egui::text::CCursor::new(len),
                                            ),
                                        ));
                                        state.store(ui.ctx(), resp.id);
                                    }
                                    self.focus_url = false;
                                }
                                // The text field gives up focus on Escape before this runs.
                                if (resp.has_focus() || resp.lost_focus())
                                    && ui.input(|i| i.key_pressed(Key::Escape))
                                {
                                    self.url_input = active_url.clone();
                                    resp.surrender_focus();
                                    self.url_editing = false;
                                    self.viewport_focused = true;
                                } else {
                                    self.url_editing = resp.has_focus();
                                    if resp.gained_focus() {
                                        self.viewport_focused = false;
                                    }
                                    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
                                    {
                                        let target = normalize_url(&self.url_input);
                                        self.url_input = target.clone();
                                        self.url_editing = false;
                                        self.viewport_focused = true;
                                        url_just_submitted = true;
                                        pending_nav_url = Some(target);
                                    }
                                }
                            });
                        });

                    ui.add_space(2.0);
                    if console_toggle_button(ui, &pal, self.show_console, active_errors > 0) {
                        want_toggle_console = true;
                    }
                });

                // Crisp 1px bottom hairline separating chrome from page viewport.
                let panel_rect = ui.max_rect().expand2(Vec2::new(10.0, 7.0));
                ui.painter().line_segment(
                    [
                        Pos2::new(panel_rect.min.x, panel_rect.max.y - 0.5),
                        Pos2::new(panel_rect.max.x, panel_rect.max.y - 0.5),
                    ],
                    Stroke::new(1.0_f32, pal.hairline),
                );
            });

        if want_toggle_console {
            self.show_console = !self.show_console;
            if self.show_console {
                self.focus_console = true;
                self.viewport_focused = false;
            } else {
                self.console_editing = false;
                self.viewport_focused = true;
            }
        }
        if want_reload {
            self.reload_active(ctx);
        }
        if let Some(target) = pending_nav_url {
            self.navigate_active(target, ctx);
        }

        // Toggleable DevTools Console & JS REPL drawer.
        let mut console_just_submitted = false;
        if self.show_console {
            let active_sid = self.tabs[self.active].session_id.clone();
            egui::TopBottomPanel::bottom("heme_console")
                .resizable(true)
                .default_height(210.0)
                .min_height(110.0)
                .max_height(460.0)
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(pal.tab_strip_bg)
                        .inner_margin(egui::Margin::symmetric(10, 6)),
                )
                .show(ctx, |ui| {
                    let top_rect = ui.max_rect().expand2(Vec2::new(10.0, 6.0));
                    ui.painter().line_segment(
                        [
                            Pos2::new(top_rect.min.x, top_rect.min.y + 0.5),
                            Pos2::new(top_rect.max.x, top_rect.min.y + 0.5),
                        ],
                        Stroke::new(1.0_f32, pal.hairline),
                    );

                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Console")
                                .strong()
                                .size(12.0)
                                .color(pal.text_primary),
                        );
                        let total = self.tabs[self.active].console.len();
                        let errs = self.tabs[self.active].console_errors;
                        ui.label(
                            egui::RichText::new(format!("{total} entries"))
                                .size(11.0)
                                .color(pal.text_muted),
                        );
                        if errs > 0 {
                            ui.label(
                                egui::RichText::new(format!("· {errs} errors"))
                                    .size(11.0)
                                    .color(pal.accent),
                            );
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Close").clicked() {
                                self.show_console = false;
                                self.console_editing = false;
                                self.viewport_focused = true;
                            }
                            if ui.small_button("Clear").clicked() {
                                self.tabs[self.active].console.clear();
                                self.tabs[self.active].console_errors = 0;
                            }
                        });
                    });

                    ui.add_space(4.0);
                    let list_h = (ui.available_height() - 32.0).max(40.0);
                    egui::ScrollArea::vertical()
                        .id_salt("heme_console_scroll")
                        .max_height(list_h)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            for entry in &self.tabs[self.active].console {
                                let (prefix, color) = match entry.level {
                                    ConsoleLevel::Log | ConsoleLevel::Info => {
                                        ("· ", pal.text_primary)
                                    }
                                    ConsoleLevel::Warn => ("! ", Color32::from_rgb(230, 175, 65)),
                                    ConsoleLevel::Error => ("✕ ", pal.accent),
                                    ConsoleLevel::Input => ("> ", pal.text_muted),
                                    ConsoleLevel::Result => ("← ", pal.secure_icon),
                                };
                                ui.label(
                                    egui::RichText::new(format!("{prefix}{}", entry.text))
                                        .monospace()
                                        .size(11.5)
                                        .color(color),
                                );
                            }
                        });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(">")
                                .monospace()
                                .strong()
                                .size(12.5)
                                .color(pal.accent),
                        );
                        let w = ui.available_width().max(80.0);
                        let resp = ui.add_sized(
                            [w, 22.0],
                            egui::TextEdit::singleline(&mut self.console_input)
                                .id(egui::Id::new("heme_console_input"))
                                .font(egui::FontId::monospace(12.0))
                                .hint_text("Evaluate JavaScript in active tab…"),
                        );
                        if self.focus_console {
                            resp.request_focus();
                            self.focus_console = false;
                        }
                        self.console_editing = resp.has_focus();
                        if resp.gained_focus() {
                            self.viewport_focused = false;
                        }
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            let expr = self.console_input.trim().to_string();
                            if !expr.is_empty() && !active_sid.is_empty() {
                                let tab = &mut self.tabs[self.active];
                                if tab.console.len() >= MAX_CONSOLE_ENTRIES {
                                    let _ = tab.console.pop_front();
                                }
                                tab.console.push_back(ConsoleEntry {
                                    level: ConsoleLevel::Input,
                                    text: expr.clone(),
                                });
                                self.client.eval_console(&active_sid, &expr);
                                self.console_input.clear();
                                self.focus_console = true;
                                console_just_submitted = true;
                            }
                        }
                    });
                });
        }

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
                // The page holds egui's keyboard focus while it has the keyboard, so that Tab,
                // arrows and Escape go to the page and not to the toolbar's buttons.
                let page_focus = ui.interact(
                    viewport_rect,
                    egui::Id::new("heme_viewport"),
                    Sense::click(),
                );
                let chrome_has_keys = self.focus_url
                    || self.url_editing
                    || self.focus_console
                    || self.console_editing
                    || self.dialog.is_some();
                if self.viewport_focused && !chrome_has_keys {
                    page_focus.request_focus();
                    ctx.memory_mut(|m| {
                        m.set_focus_lock_filter(
                            page_focus.id,
                            egui::EventFilter {
                                tab: true,
                                horizontal_arrows: true,
                                vertical_arrows: true,
                                escape: true,
                            },
                        )
                    });
                } else if page_focus.has_focus() {
                    page_focus.surrender_focus();
                }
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
                            let caret_color = if tab.caret_dark {
                                Color32::from_rgb(20, 20, 24)
                            } else {
                                Color32::from_rgb(240, 240, 245)
                            };
                            painter.line_segment(
                                [Pos2::new(x, y0), Pos2::new(x, y1)],
                                Stroke::new(1.5_f32, caret_color),
                            );
                        }
                        let wait_ms = 530 - (elapsed_ms % 530) as u64;
                        ctx.request_repaint_after(std::time::Duration::from_millis(
                            wait_ms.max(16),
                        ));
                    }
                }

                // Draw subtle overlay scrollbars (Blood's paint engine draws none).
                draw_overlay_scrollbars(&painter, viewport_rect, tab);

                // Bottom-left hover URL pill.
                if !tab.hover_url.is_empty() {
                    draw_hover_pill(&painter, viewport_rect, &tab.hover_url);
                }
            });

        // Forward pointer/wheel/key events to active tab (suppressed while context menu is open).
        let active_sid = self.tabs[self.active].session_id.clone();
        if !url_just_submitted
            && !console_just_submitted
            && self.context_menu.is_none()
            && !active_sid.is_empty()
            && viewport_rect.width() > 0.0
            && viewport_rect.height() > 0.0
        {
            self.forward_viewport_input(ctx, viewport_rect, &active_sid);
        }

        // Right-click context menu overlay.
        if let Some(menu) = self.context_menu.clone() {
            let screen = ctx.screen_rect();
            let menu_w = 196.0_f32;
            let menu_h = if menu.hover_url.is_empty() {
                168.0
            } else {
                226.0
            };
            let pos = Pos2::new(
                menu.pos.x.min((screen.max.x - menu_w - 8.0).max(8.0)),
                menu.pos.y.min((screen.max.y - menu_h - 8.0).max(8.0)),
            );
            let mut close_menu = false;
            let mut open_link_url: Option<String> = None;
            let mut copy_link_url: Option<String> = None;
            let mut do_back = false;
            let mut do_forward = false;
            let mut do_reload = false;
            let mut do_copy = false;
            let mut do_console = false;

            let area_resp = egui::Area::new(egui::Id::new("heme_context_menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(pal.toolbar_bg)
                        .stroke(Stroke::new(1.0_f32, pal.tab_border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(6, 6))
                        .show(ui, |ui| {
                            ui.set_width(menu_w);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            if !menu.hover_url.is_empty() {
                                if context_menu_item(ui, &pal, "Open Link in New Tab") {
                                    open_link_url = Some(menu.hover_url.clone());
                                    close_menu = true;
                                }
                                if context_menu_item(ui, &pal, "Copy Link Address") {
                                    copy_link_url = Some(menu.hover_url.clone());
                                    close_menu = true;
                                }
                                ui.add(egui::Separator::default().spacing(6.0));
                            }
                            if context_menu_item(ui, &pal, "Back") {
                                do_back = true;
                                close_menu = true;
                            }
                            if context_menu_item(ui, &pal, "Forward") {
                                do_forward = true;
                                close_menu = true;
                            }
                            if context_menu_item(ui, &pal, "Reload") {
                                do_reload = true;
                                close_menu = true;
                            }
                            ui.add(egui::Separator::default().spacing(6.0));
                            if context_menu_item(ui, &pal, "Copy") {
                                do_copy = true;
                                close_menu = true;
                            }
                            let console_lbl = if self.show_console {
                                "Hide Console"
                            } else {
                                "Inspect / Console"
                            };
                            if context_menu_item(ui, &pal, console_lbl) {
                                do_console = true;
                                close_menu = true;
                            }
                        });
                });

            let clicked_outside = ctx.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| !area_resp.response.rect.contains(p))
            });
            if close_menu || clicked_outside {
                self.context_menu = None;
                self.viewport_focused = !self.url_editing && !self.console_editing;
            }
            if let Some(url) = open_link_url {
                let dpr = self.effective_dpr(ctx.pixels_per_point());
                let w = (self.last_viewport_rect.width().round() as u32).max(320);
                let h = (self.last_viewport_rect.height().round() as u32).max(240);
                self.open_new_tab(url, w, h, dpr);
            }
            if let Some(url) = copy_link_url {
                if let Some(cb) = &mut self.clipboard {
                    let _ = cb.set_text(url);
                }
            }
            if do_back && !active_sid.is_empty() {
                self.client.go_back(&active_sid);
            }
            if do_forward && !active_sid.is_empty() {
                self.client.go_forward(&active_sid);
            }
            if do_reload {
                self.reload_active(ctx);
            }
            if do_copy && !active_sid.is_empty() {
                self.client.copy_selection(&active_sid, false);
            }
            if do_console {
                self.show_console = !self.show_console;
                if self.show_console {
                    self.focus_console = true;
                    self.viewport_focused = false;
                }
            }
        }

        // JS alert/confirm/prompt modal.
        if let Some(dialog) = self.dialog.clone() {
            let mut decision: Option<(bool, Option<String>)> = None;
            let from = self
                .tabs
                .iter()
                .find(|t| t.session_id == dialog.session_id)
                .map(|t| t.label())
                .unwrap_or_default();
            egui::Window::new(format!(
                "Page {} — {}",
                dialog.dialog_type,
                clip_text(&from, 40)
            ))
            .id(egui::Id::new("heme_js_dialog"))
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| ui.label(&dialog.message));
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
            if decision.is_none() {
                // A held key must not answer the next dialog too.
                let fresh = |want: Key| {
                    ctx.input(|i| {
                        i.events.iter().any(|e| {
                            matches!(e, Event::Key { key, pressed: true, repeat: false, .. } if *key == want)
                        })
                    })
                };
                let is_prompt = dialog.dialog_type == "prompt";
                if fresh(Key::Enter) {
                    decision = Some((true, is_prompt.then(|| self.dialog_input.clone())));
                } else if fresh(Key::Escape) {
                    decision = Some((dialog.dialog_type == "alert", None));
                }
            }
            if let Some((accept, prompt)) = decision {
                self.client
                    .handle_js_dialog(&dialog.session_id, accept, prompt.as_deref());
                self.dialog = None;
                self.next_dialog();
            }
        }
    }
}

/// The browser profile: per user, and readable by that user only.
fn profile_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support"))
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home.map(|h| h.join(".local/share")))
    };
    let Some(base) = base else {
        // No home directory: the engine runs without a stored profile.
        return std::env::temp_dir().join(format!("heme-profile-{}", std::process::id()));
    };
    let dir = base.join("Heme").join("profile");
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    dir
}

/// Longest text of one console entry or dialog that Heme lays out.
const MAX_SHOWN_CHARS: usize = 4096;

/// How long after a click or key press a page may open a pop-up.
const POPUP_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

const MAX_TABS: usize = 100;

fn clip_text(text: &str, max_chars: usize) -> std::borrow::Cow<'_, str> {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", &text[..cut]).into(),
        None => text.into(),
    }
}

/// A killed engine cannot remove its framebuffer file, which is tens of megabytes per tab.
fn remove_orphaned_framebuffer(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        let owned = dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("blood-fb-"));
        if owned {
            // Fails, as it should, while other tabs' files remain.
            let _ = std::fs::remove_dir(dir);
        }
    }
}

fn draw_overlay_scrollbars(painter: &egui::Painter, rect: Rect, tab: &Tab) {
    let vw = tab.viewport_w.max(1.0);
    let vh = tab.viewport_h.max(1.0);
    let color = Color32::from_rgba_unmultiplied(90, 90, 90, 130);

    if tab.content_h > vh + 1.0 {
        let track_h = (rect.height() - 8.0).max(0.0);
        let thumb_h = (track_h * (vh / tab.content_h)).max(24.0).min(track_h);
        let max_scroll = (tab.content_h - vh).max(1.0);
        let frac = (tab.scroll_y / max_scroll).clamp(0.0, 1.0);
        let y = rect.min.y + 4.0 + frac * (track_h - thumb_h);
        let bar = Rect::from_min_size(Pos2::new(rect.max.x - 9.0, y), Vec2::new(6.0, thumb_h));
        painter.rect_filled(bar, CornerRadius::same(3), color);
    }

    if tab.content_w > vw + 1.0 {
        let track_w = (rect.width() - 16.0).max(0.0);
        let thumb_w = (track_w * (vw / tab.content_w)).max(24.0).min(track_w);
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
    let mut q = String::with_capacity(s.len() + 8);
    for b in s.bytes() {
        match b {
            b' ' => q.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                q.push(b as char)
            }
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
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

/// The DOM `key`, `code` and Windows virtual key code of a key.
fn map_key(key: Key, shift: bool) -> Option<(String, &'static str, u32)> {
    const LETTERS: [(Key, &str); 26] = [
        (Key::A, "KeyA"),
        (Key::B, "KeyB"),
        (Key::C, "KeyC"),
        (Key::D, "KeyD"),
        (Key::E, "KeyE"),
        (Key::F, "KeyF"),
        (Key::G, "KeyG"),
        (Key::H, "KeyH"),
        (Key::I, "KeyI"),
        (Key::J, "KeyJ"),
        (Key::K, "KeyK"),
        (Key::L, "KeyL"),
        (Key::M, "KeyM"),
        (Key::N, "KeyN"),
        (Key::O, "KeyO"),
        (Key::P, "KeyP"),
        (Key::Q, "KeyQ"),
        (Key::R, "KeyR"),
        (Key::S, "KeyS"),
        (Key::T, "KeyT"),
        (Key::U, "KeyU"),
        (Key::V, "KeyV"),
        (Key::W, "KeyW"),
        (Key::X, "KeyX"),
        (Key::Y, "KeyY"),
        (Key::Z, "KeyZ"),
    ];
    const DIGITS: [(Key, &str); 10] = [
        (Key::Num0, "Digit0"),
        (Key::Num1, "Digit1"),
        (Key::Num2, "Digit2"),
        (Key::Num3, "Digit3"),
        (Key::Num4, "Digit4"),
        (Key::Num5, "Digit5"),
        (Key::Num6, "Digit6"),
        (Key::Num7, "Digit7"),
        (Key::Num8, "Digit8"),
        (Key::Num9, "Digit9"),
    ];
    const FUNCTION: [(Key, &str); 12] = [
        (Key::F1, "F1"),
        (Key::F2, "F2"),
        (Key::F3, "F3"),
        (Key::F4, "F4"),
        (Key::F5, "F5"),
        (Key::F6, "F6"),
        (Key::F7, "F7"),
        (Key::F8, "F8"),
        (Key::F9, "F9"),
        (Key::F10, "F10"),
        (Key::F11, "F11"),
        (Key::F12, "F12"),
    ];
    if let Some(i) = LETTERS.iter().position(|(k, _)| *k == key) {
        let base = if shift { b'A' } else { b'a' };
        let name = ((base + i as u8) as char).to_string();
        return Some((name, LETTERS[i].1, 65 + i as u32));
    }
    if let Some(i) = DIGITS.iter().position(|(k, _)| *k == key) {
        return Some((i.to_string(), DIGITS[i].1, 48 + i as u32));
    }
    if let Some(i) = FUNCTION.iter().position(|(k, _)| *k == key) {
        return Some((FUNCTION[i].1.to_string(), FUNCTION[i].1, 112 + i as u32));
    }
    // `code` names the key's place on a US keyboard.
    let (name, code, vk) = match key {
        Key::Enter => ("Enter", "Enter", 13),
        Key::Backspace => ("Backspace", "Backspace", 8),
        Key::Delete => ("Delete", "Delete", 46),
        Key::Insert => ("Insert", "Insert", 45),
        Key::Tab => ("Tab", "Tab", 9),
        Key::Escape => ("Escape", "Escape", 27),
        Key::ArrowLeft => ("ArrowLeft", "ArrowLeft", 37),
        Key::ArrowUp => ("ArrowUp", "ArrowUp", 38),
        Key::ArrowRight => ("ArrowRight", "ArrowRight", 39),
        Key::ArrowDown => ("ArrowDown", "ArrowDown", 40),
        Key::Home => ("Home", "Home", 36),
        Key::End => ("End", "End", 35),
        Key::PageUp => ("PageUp", "PageUp", 33),
        Key::PageDown => ("PageDown", "PageDown", 34),
        Key::Space => (" ", "Space", 32),
        Key::Minus => ("-", "Minus", 189),
        Key::Equals => ("=", "Equal", 187),
        Key::Plus => ("+", "Equal", 187),
        Key::Comma => (",", "Comma", 188),
        Key::Period => (".", "Period", 190),
        Key::Slash => ("/", "Slash", 191),
        Key::Questionmark => ("?", "Slash", 191),
        Key::Backtick => ("`", "Backquote", 192),
        Key::OpenBracket => ("[", "BracketLeft", 219),
        Key::OpenCurlyBracket => ("{", "BracketLeft", 219),
        Key::Backslash => ("\\", "Backslash", 220),
        Key::Pipe => ("|", "Backslash", 220),
        Key::CloseBracket => ("]", "BracketRight", 221),
        Key::CloseCurlyBracket => ("}", "BracketRight", 221),
        Key::Quote => ("'", "Quote", 222),
        Key::Semicolon => (";", "Semicolon", 186),
        Key::Colon => (":", "Semicolon", 186),
        Key::Exclamationmark => ("!", "Digit1", 49),
        _ => return None,
    };
    Some((name.to_string(), code, vk))
}

#[derive(Copy, Clone)]
struct ChromePalette {
    tab_strip_bg: Color32,
    toolbar_bg: Color32,
    tab_hover_bg: Color32,
    tab_border: Color32,
    omnibox_bg: Color32,
    omnibox_focus_bg: Color32,
    omnibox_border: Color32,
    button_hover_bg: Color32,
    pill_bg: Color32,
    text_primary: Color32,
    text_muted: Color32,
    icon_color: Color32,
    secure_icon: Color32,
    hairline: Color32,
    accent: Color32,
    accent_soft: Color32,
}

impl ChromePalette {
    fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                tab_strip_bg: Color32::from_rgb(20, 20, 24),
                toolbar_bg: Color32::from_rgb(31, 32, 38),
                tab_hover_bg: Color32::from_rgb(38, 39, 46),
                tab_border: Color32::from_rgb(48, 50, 58),
                omnibox_bg: Color32::from_rgb(22, 23, 28),
                omnibox_focus_bg: Color32::from_rgb(18, 19, 24),
                omnibox_border: Color32::from_rgb(52, 54, 64),
                button_hover_bg: Color32::from_rgb(46, 48, 56),
                pill_bg: Color32::from_rgb(30, 31, 37),
                text_primary: Color32::from_rgb(236, 238, 244),
                text_muted: Color32::from_rgb(154, 158, 170),
                icon_color: Color32::from_rgb(198, 202, 214),
                secure_icon: Color32::from_rgb(104, 194, 140),
                hairline: Color32::from_rgb(46, 48, 56),
                accent: Color32::from_rgb(214, 58, 72),
                accent_soft: Color32::from_rgba_unmultiplied(214, 58, 72, 42),
            }
        } else {
            Self {
                tab_strip_bg: Color32::from_rgb(224, 227, 233),
                toolbar_bg: Color32::from_rgb(247, 248, 250),
                tab_hover_bg: Color32::from_rgb(235, 238, 243),
                tab_border: Color32::from_rgb(206, 210, 218),
                omnibox_bg: Color32::from_rgb(236, 239, 244),
                omnibox_focus_bg: Color32::WHITE,
                omnibox_border: Color32::from_rgb(212, 216, 224),
                button_hover_bg: Color32::from_rgb(229, 232, 238),
                pill_bg: Color32::from_rgb(234, 237, 242),
                text_primary: Color32::from_rgb(26, 28, 34),
                text_muted: Color32::from_rgb(104, 110, 122),
                icon_color: Color32::from_rgb(76, 82, 94),
                secure_icon: Color32::from_rgb(36, 138, 78),
                hairline: Color32::from_rgb(212, 216, 224),
                accent: Color32::from_rgb(194, 38, 54),
                accent_soft: Color32::from_rgba_unmultiplied(194, 38, 54, 28),
            }
        }
    }
}

enum TabAction {
    None,
    Select,
    Close,
}

fn draw_tab_item(
    ui: &mut egui::Ui,
    pal: &ChromePalette,
    tab: &Tab,
    width: f32,
    is_active: bool,
    show_sep: bool,
    time_s: f64,
) -> TabAction {
    let height = 30.0_f32;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter();

    if show_sep && !hovered {
        painter.line_segment(
            [
                Pos2::new(rect.min.x - 1.0, rect.min.y + 7.0),
                Pos2::new(rect.min.x - 1.0, rect.max.y - 7.0),
            ],
            Stroke::new(1.0_f32, pal.hairline),
        );
    }

    if is_active {
        let radius = CornerRadius {
            nw: 8,
            ne: 8,
            sw: 0,
            se: 0,
        };
        painter.rect_filled(rect, radius, pal.toolbar_bg);
        // Subtle top/side border so active tab rises cleanly into the toolbar.
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, pal.tab_border),
            egui::StrokeKind::Inside,
        );
        // Erase bottom border on active tab so it fuses seamlessly with the toolbar.
        painter.line_segment(
            [
                Pos2::new(rect.min.x + 1.0, rect.max.y - 0.5),
                Pos2::new(rect.max.x - 1.0, rect.max.y - 0.5),
            ],
            Stroke::new(1.5_f32, pal.toolbar_bg),
        );
    } else if hovered {
        let hover_rect = rect.shrink2(Vec2::new(0.0, 2.0));
        painter.rect_filled(hover_rect, CornerRadius::same(7), pal.tab_hover_bg);
    }

    // Close button hit-box on right edge of tab.
    let close_rect = Rect::from_center_size(
        Pos2::new(rect.max.x - 14.0, rect.center().y),
        Vec2::new(18.0, 18.0),
    );
    let close_hovered = ui
        .ctx()
        .input(|i| i.pointer.latest_pos())
        .is_some_and(|p| close_rect.contains(p));

    // Leading status indicator: animated crimson arc while loading, subtle dot when active.
    let dot_center = Pos2::new(rect.min.x + 14.0, rect.center().y);
    if tab.loading {
        let r = 4.2_f32;
        let base_a = (time_s * 5.0) as f32;
        let steps = 10;
        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = base_a + (i as f32 / steps as f32) * 3.8;
                Pos2::new(dot_center.x + r * a.cos(), dot_center.y + r * a.sin())
            })
            .collect();
        painter.add(egui::Shape::line(pts, Stroke::new(1.6_f32, pal.accent)));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(33));
    } else if is_active {
        painter.circle_filled(dot_center, 3.0, pal.accent);
    } else {
        painter.circle_filled(dot_center, 2.5, pal.text_muted.linear_multiply(0.55));
    }

    // Clipped title text.
    let text_left = rect.min.x + 25.0;
    let text_right = close_rect.min.x - 4.0;
    let text_avail = (text_right - text_left).max(12.0);
    let text_color = if is_active {
        pal.text_primary
    } else {
        pal.text_muted
    };
    let galley = painter.layout_no_wrap(
        truncate_label(&tab.label(), text_avail),
        egui::FontId::proportional(12.2),
        text_color,
    );
    let text_pos = Pos2::new(text_left, rect.center().y - galley.size().y * 0.5);
    painter
        .with_clip_rect(Rect::from_min_max(
            Pos2::new(text_left, rect.min.y),
            Pos2::new(text_right, rect.max.y),
        ))
        .galley(text_pos, galley, text_color);

    // Draw close 'x' button (always visible on active/hovered tabs).
    if is_active || hovered {
        if close_hovered {
            painter.circle_filled(close_rect.center(), 8.5, pal.button_hover_bg);
        }
        let x_color = if close_hovered {
            pal.text_primary
        } else {
            pal.text_muted
        };
        let c = close_rect.center();
        let d = 3.2_f32;
        let x_stroke = Stroke::new(1.35_f32, x_color);
        painter.line_segment(
            [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
            x_stroke,
        );
        painter.line_segment(
            [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
            x_stroke,
        );
    }

    if resp.middle_clicked() {
        return TabAction::Close;
    }
    if resp.clicked() {
        if close_hovered {
            return TabAction::Close;
        }
        return TabAction::Select;
    }
    TabAction::None
}

fn truncate_label(raw: &str, max_px: f32) -> String {
    let max_chars = ((max_px / 6.8).floor() as usize).clamp(4, 32);
    if raw.chars().count() <= max_chars {
        raw.to_string()
    } else {
        let cut = max_chars.saturating_sub(1);
        format!("{}…", raw.chars().take(cut).collect::<String>())
    }
}

fn new_tab_button(ui: &mut egui::Ui, pal: &ChromePalette) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(26.0, 26.0), Sense::click());
    let painter = ui.painter();
    if resp.hovered() || resp.is_pointer_button_down_on() {
        painter.circle_filled(rect.center(), 12.0, pal.button_hover_bg);
    }
    let c = rect.center();
    let s = Stroke::new(
        1.6_f32,
        if resp.hovered() {
            pal.text_primary
        } else {
            pal.icon_color
        },
    );
    painter.line_segment([Pos2::new(c.x - 4.5, c.y), Pos2::new(c.x + 4.5, c.y)], s);
    painter.line_segment([Pos2::new(c.x, c.y - 4.5), Pos2::new(c.x, c.y + 4.5)], s);
    resp.on_hover_text("New Tab (Cmd+T)").clicked()
}

fn scale_pill_button(ui: &mut egui::Ui, pal: &ChromePalette, hidpi: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(30.0, 20.0), Sense::click());
    let painter = ui.painter();
    let fill = if hidpi {
        pal.accent_soft
    } else if resp.hovered() {
        pal.button_hover_bg
    } else {
        pal.pill_bg
    };
    let border = if hidpi {
        pal.accent.linear_multiply(0.55)
    } else {
        pal.hairline
    };
    let fg = if hidpi { pal.accent } else { pal.text_muted };
    painter.rect_filled(rect, CornerRadius::same(10), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    let galley = painter.layout_no_wrap(
        if hidpi { "2x" } else { "1x" }.into(),
        egui::FontId::proportional(11.0),
        fg,
    );
    painter.galley(rect.center() - galley.size() * 0.5, galley, fg);
    resp.on_hover_text("Toggle 1x (faster CPU paint) vs native HiDPI (2x)")
        .clicked()
}

fn draw_metrics_pill(ui: &mut egui::Ui, pal: &ChromePalette, fps: f32, rss_mb: f32) {
    let text = format!("{fps:.0} fps · {rss_mb:.0} MB");
    let galley =
        ui.painter()
            .layout_no_wrap(text, egui::FontId::proportional(11.0), pal.text_muted);
    let size = Vec2::new((galley.size().x + 14.0).max(96.0), 20.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), pal.pill_bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0_f32, pal.hairline),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.center() - galley.size() * 0.5, galley, pal.text_muted);
}

fn draw_scheme_icon(ui: &mut egui::Ui, pal: &ChromePalette, url: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    if url.starts_with("https://") {
        let color = pal.secure_icon;
        let body = Rect::from_min_size(Pos2::new(c.x - 4.0, c.y - 0.5), Vec2::new(8.0, 5.8));
        painter.rect_filled(body, CornerRadius::same(1), color);
        let steps = 8;
        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = std::f32::consts::PI + (i as f32 / steps as f32) * std::f32::consts::PI;
                Pos2::new(c.x + 2.5 * a.cos(), c.y - 0.5 + 3.0 * a.sin())
            })
            .collect();
        painter.add(egui::Shape::line(pts, Stroke::new(1.3_f32, color)));
    } else if url.starts_with("http://") {
        painter.circle_stroke(c, 4.5, Stroke::new(1.2_f32, pal.text_muted));
        painter.line_segment(
            [Pos2::new(c.x - 4.2, c.y), Pos2::new(c.x + 4.2, c.y)],
            Stroke::new(1.0_f32, pal.text_muted),
        );
    } else {
        painter.circle_filled(c, 3.0, pal.accent);
    }
}

fn console_toggle_button(
    ui: &mut egui::Ui,
    pal: &ChromePalette,
    active: bool,
    has_errors: bool,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), Sense::click());
    let painter = ui.painter();
    if active {
        painter.circle_filled(rect.center(), 13.0, pal.accent_soft);
    } else if resp.hovered() || resp.is_pointer_button_down_on() {
        painter.circle_filled(rect.center(), 13.0, pal.button_hover_bg);
    }
    let fg = if active {
        pal.accent
    } else if resp.hovered() {
        pal.text_primary
    } else {
        pal.icon_color
    };
    let c = rect.center();
    let s = Stroke::new(1.5_f32, fg);
    // Crisp `>_` console glyph.
    painter.line_segment(
        [Pos2::new(c.x - 5.5, c.y - 3.5), Pos2::new(c.x - 1.5, c.y)],
        s,
    );
    painter.line_segment(
        [Pos2::new(c.x - 5.5, c.y + 3.5), Pos2::new(c.x - 1.5, c.y)],
        s,
    );
    painter.line_segment(
        [
            Pos2::new(c.x + 0.5, c.y + 3.5),
            Pos2::new(c.x + 5.5, c.y + 3.5),
        ],
        s,
    );
    if has_errors {
        painter.circle_filled(
            Pos2::new(rect.max.x - 5.0, rect.min.y + 5.0),
            3.0,
            pal.accent,
        );
    }
    resp.on_hover_text("Toggle Console (Cmd+Option+I)")
        .clicked()
}

fn context_menu_item(ui: &mut egui::Ui, pal: &ChromePalette, label: &str) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::click());
    let painter = ui.painter();
    if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(5), pal.button_hover_bg);
    }
    let galley = painter.layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(12.5),
        pal.text_primary,
    );
    let pos = Pos2::new(rect.min.x + 8.0, rect.center().y - galley.size().y * 0.5);
    painter.galley(pos, galley, pal.text_primary);
    resp.clicked()
}

#[derive(Copy, Clone)]
enum NavIcon {
    Back,
    Forward,
    Reload,
    Loading,
}

fn nav_icon_button(ui: &mut egui::Ui, pal: &ChromePalette, icon: NavIcon, tooltip: &str) -> bool {
    let size = Vec2::new(28.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let painter = ui.painter();
    if resp.hovered() || resp.is_pointer_button_down_on() {
        painter.circle_filled(rect.center(), 13.0, pal.button_hover_bg);
    }
    let fg = if resp.hovered() {
        pal.text_primary
    } else {
        pal.icon_color
    };
    let stroke = Stroke::new(1.65_f32, fg);
    let c = rect.center();
    match icon {
        NavIcon::Back => {
            painter.line_segment(
                [Pos2::new(c.x + 5.0, c.y), Pos2::new(c.x - 4.5, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - 0.5, c.y - 4.5), Pos2::new(c.x - 5.0, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - 0.5, c.y + 4.5), Pos2::new(c.x - 5.0, c.y)],
                stroke,
            );
        }
        NavIcon::Forward => {
            painter.line_segment(
                [Pos2::new(c.x - 5.0, c.y), Pos2::new(c.x + 4.5, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + 0.5, c.y - 4.5), Pos2::new(c.x + 5.0, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + 0.5, c.y + 4.5), Pos2::new(c.x + 5.0, c.y)],
                stroke,
            );
        }
        NavIcon::Reload => {
            let r = 5.5_f32;
            let steps = 16;
            let start = -0.35_f32;
            let end = std::f32::consts::TAU - 1.15;
            let pts: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let a = start + (end - start) * (i as f32 / steps as f32);
                    Pos2::new(c.x + r * a.cos(), c.y + r * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(pts, stroke));
            let tip = Pos2::new(c.x + r * start.cos(), c.y + r * start.sin());
            painter.line_segment([tip, Pos2::new(tip.x - 3.5, tip.y - 1.2)], stroke);
            painter.line_segment([tip, Pos2::new(tip.x + 0.8, tip.y - 3.8)], stroke);
        }
        NavIcon::Loading => {
            let d = 4.2_f32;
            let s = Stroke::new(1.7_f32, pal.accent);
            painter.line_segment(
                [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
                s,
            );
            painter.line_segment(
                [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
                s,
            );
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
            let in_left = (-24.0..=-11.0).contains(&px) && (-28.0..=28.0).contains(&py);
            let in_right = (11.0..=24.0).contains(&px) && (-28.0..=28.0).contains(&py);
            let in_bar = (-11.0..=11.0).contains(&px) && (-6.5..=6.5).contains(&py);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_keeps_characters_that_mean_something_in_a_url() {
        assert_eq!(
            normalize_url("c# & c++ 100%?"),
            "https://duckduckgo.com/?q=c%23+%26+c%2B%2B+100%25%3F"
        );
        assert_eq!(normalize_url("example.com"), "https://example.com");
    }

    #[test]
    fn clipped_text_ends_on_a_character_boundary() {
        assert_eq!(clip_text("héllo", 2), "hé…");
        assert_eq!(clip_text("héllo", 5), "héllo");
    }

    #[test]
    fn keys_carry_their_dom_names() {
        assert_eq!(map_key(Key::A, false), Some(("a".into(), "KeyA", 65)));
        assert_eq!(map_key(Key::Z, true), Some(("Z".into(), "KeyZ", 90)));
        assert_eq!(map_key(Key::Num7, false), Some(("7".into(), "Digit7", 55)));
        assert_eq!(map_key(Key::F5, false), Some(("F5".into(), "F5", 116)));
        assert_eq!(map_key(Key::Slash, false), Some(("/".into(), "Slash", 191)));
    }
}
