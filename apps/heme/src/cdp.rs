use std::collections::HashMap;
use std::io::{Read, Write};
#[cfg(not(unix))]
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
#[cfg(not(unix))]
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;

#[cfg(not(unix))]
use serde::Deserialize;
use serde_json::{json, Value};
#[cfg(not(unix))]
use tungstenite::Message;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLevel {
    Log,
    Info,
    Warn,
    Error,
    Input,
    Result,
}

#[derive(Debug, Clone)]
pub struct ConsoleEntry {
    pub level: ConsoleLevel,
    pub text: String,
}

#[derive(Debug, Clone, Copy)]
pub struct CaretRect {
    pub x: f32,
    pub y: f32,
    pub h: f32,
}

#[derive(Debug, Clone)]
pub struct FrameReady {
    pub session_id: String,
    pub seq: u64,
    pub overflow: bool,
    pub required_bytes: usize,
    pub offset: usize,
    pub byte_length: usize,
    pub width: usize,
    pub height: usize,
    #[allow(dead_code)]
    pub device_scale_factor: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub content_width: f32,
    pub content_height: f32,
    pub cursor: String,
    pub hover_url: String,
    pub caret: Option<CaretRect>,
}

#[derive(Debug, Clone)]
pub struct JsDialog {
    pub session_id: String,
    pub dialog_type: String,
    pub message: String,
    pub default_prompt: String,
}

#[derive(Debug)]
pub enum EngineEvent {
    TabAttached {
        tab_id: u64,
        target_id: String,
        session_id: String,
    },
    FramebufferAttached {
        session_id: String,
        path: String,
        slot_bytes: usize,
        slots: u32,
    },
    TargetInfo {
        target_id: String,
        url: String,
        title: String,
    },
    Navigated {
        session_id: String,
        url: String,
    },
    NavigationFailed {
        session_id: String,
        url: String,
        error: String,
    },
    TargetCrashed {
        session_id: String,
        retry_url: Option<String>,
    },
    LoadingChanged {
        session_id: String,
        loading: bool,
    },
    FrameReady(FrameReady),
    PointerState {
        session_id: String,
        cursor: String,
        hover_url: String,
    },
    ClipboardText {
        text: String,
    },
    ConsoleLog {
        session_id: String,
        entry: ConsoleEntry,
    },
    JsDialog(JsDialog),
    PopupCreated {
        target_id: String,
        url: String,
        title: String,
    },
    TargetClosed {
        target_id: String,
    },
    Error(String),
}

enum CdpReq {
    CreateTab {
        tab_id: u64,
        url: String,
        slot_bytes: usize,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
        dark: bool,
    },
    AttachExistingTarget {
        tab_id: u64,
        target_id: String,
        slot_bytes: usize,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
        dark: bool,
    },
    CloseTab {
        session_id: String,
        target_id: String,
    },
    Command {
        session_id: Option<String>,
        method: String,
        params: Value,
        tag: ReplyTag,
    },
    HistoryStep {
        session_id: String,
        delta: i32,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
enum ReplyTag {
    Ignore,
    CreateTarget {
        tab_id: u64,
        url: String,
        slot_bytes: usize,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
        dark: bool,
    },
    AttachTarget {
        tab_id: u64,
        target_id: String,
        url: Option<String>,
        slot_bytes: usize,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
        dark: bool,
    },
    AttachFramebuffer {
        session_id: String,
    },
    HistoryStep {
        session_id: String,
        delta: i32,
    },
    Navigate {
        session_id: String,
        url: String,
    },
    ConsoleEval {
        session_id: String,
    },
    CopySelection,
}

pub struct BloodClient {
    child: Child,
    tx: Sender<CdpReq>,
    rx: Receiver<EngineEvent>,
}

impl BloodClient {
    #[cfg(unix)]
    pub fn launch(
        binary: PathBuf,
        user_data_dir: Option<PathBuf>,
        repaint_ctx: egui::Context,
    ) -> Result<Self, String> {
        let (c_read, p_write) = make_pipe()?;
        let (p_read, c_write) = make_pipe()?;

        let mut cmd = Command::new(&binary);
        cmd.arg("serve")
            .arg("--cdp")
            .arg("--remote-debugging-pipe")
            .arg("--no-startup-window")
            .arg("--process-per-page")
            .arg("--page-memory-mb")
            .arg("1536")
            .arg("--disable-back-forward-cache");
        if let Some(dir) = user_data_dir {
            cmd.arg("--user-data-dir").arg(dir);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        // SAFETY: Only async-signal-safe POSIX fd calls (`dup`, `dup2`, `fcntl`, `close`)
        // run between `fork` and `exec` to bind Blood's `--remote-debugging-pipe` on fds 3 & 4.
        unsafe {
            cmd.pre_exec(move || {
                let r_fd = c_read;
                let mut w_fd = c_write;
                if w_fd == 3 {
                    let moved = libc::dup(w_fd);
                    if moved < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    w_fd = moved;
                }
                if r_fd == 3 {
                    clear_cloexec(3)?;
                } else if libc::dup2(r_fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if w_fd == 4 {
                    clear_cloexec(4)?;
                } else if libc::dup2(w_fd, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if r_fd != 3 && r_fd != 4 {
                    libc::close(r_fd);
                }
                if w_fd != 3 && w_fd != 4 {
                    libc::close(w_fd);
                }
                Ok(())
            });
        }

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    libc::close(c_read);
                    libc::close(p_write);
                    libc::close(p_read);
                    libc::close(c_write);
                }
                return Err(format!("failed to launch {}: {e}", binary.display()));
            }
        };

        // Close child ends in parent; wrap parent ends in owned `File`s.
        unsafe {
            libc::close(c_read);
            libc::close(c_write);
        }
        let rx_file = unsafe { File::from_raw_fd(p_read) };
        let tx_file = unsafe { File::from_raw_fd(p_write) };
        set_nonblocking(rx_file.as_raw_fd())?;

        let (tx, req_rx) = mpsc::channel::<CdpReq>();
        let (ev_tx, rx) = mpsc::channel::<EngineEvent>();
        let transport = CdpTransport::Pipe {
            rx: rx_file,
            tx: Some(tx_file),
            rx_buf: Vec::with_capacity(8192),
        };

        thread::Builder::new()
            .name("heme-cdp".into())
            .spawn(move || cdp_loop(transport, req_rx, ev_tx, repaint_ctx))
            .map_err(|e| format!("spawn cdp thread: {e}"))?;

        Ok(Self { child, tx, rx })
    }

    #[cfg(not(unix))]
    pub fn launch(
        binary: PathBuf,
        user_data_dir: Option<PathBuf>,
        repaint_ctx: egui::Context,
    ) -> Result<Self, String> {
        let port = pick_free_port()?;
        let mut cmd = Command::new(&binary);
        cmd.arg("serve")
            .arg("--cdp")
            .arg("--port")
            .arg(port.to_string())
            .arg("--no-startup-window")
            .arg("--process-per-page")
            .arg("--page-memory-mb")
            .arg("1536")
            .arg("--disable-back-forward-cache");
        if let Some(dir) = user_data_dir {
            cmd.arg("--user-data-dir").arg(dir);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to launch {}: {e}", binary.display()))?;

        let ws_url = match wait_for_cdp(port, &mut child) {
            Ok(u) => u,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let (ws, _) = tungstenite::connect(&ws_url).map_err(|e| format!("ws connect: {e}"))?;
        if let tungstenite::stream::MaybeTlsStream::Plain(ref stream) = ws.get_ref() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
        }

        let (tx, req_rx) = mpsc::channel::<CdpReq>();
        let (ev_tx, rx) = mpsc::channel::<EngineEvent>();
        let transport = CdpTransport::WebSocket(ws);

        thread::Builder::new()
            .name("heme-cdp".into())
            .spawn(move || cdp_loop(transport, req_rx, ev_tx, repaint_ctx))
            .map_err(|e| format!("spawn cdp thread: {e}"))?;

        Ok(Self { child, tx, rx })
    }

    pub fn child_pid(&self) -> u32 {
        self.child.id()
    }

    pub fn drain_events(&self) -> Vec<EngineEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_tab(
        &self,
        tab_id: u64,
        url: String,
        slot_bytes: usize,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
        dark: bool,
    ) {
        let _ = self.tx.send(CdpReq::CreateTab {
            tab_id,
            url,
            slot_bytes,
            slots,
            width,
            height,
            dpr,
            dark,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn attach_existing_target(
        &self,
        tab_id: u64,
        target_id: String,
        slot_bytes: usize,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
        dark: bool,
    ) {
        let _ = self.tx.send(CdpReq::AttachExistingTarget {
            tab_id,
            target_id,
            slot_bytes,
            slots,
            width,
            height,
            dpr,
            dark,
        });
    }

    pub fn close_tab(&self, session_id: String, target_id: String) {
        let _ = self.tx.send(CdpReq::CloseTab {
            session_id,
            target_id,
        });
    }

    pub fn navigate(&self, session_id: &str, url: &str) {
        let _ = self.tx.send(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: "Page.navigate".into(),
            params: json!({ "url": url }),
            tag: ReplyTag::Navigate {
                session_id: session_id.to_string(),
                url: url.to_string(),
            },
        });
    }

    pub fn reload(&self, session_id: &str) {
        self.send_session(session_id, "Page.reload", json!({}));
    }

    pub fn go_back(&self, session_id: &str) {
        let _ = self.tx.send(CdpReq::HistoryStep {
            session_id: session_id.to_string(),
            delta: -1,
        });
    }

    pub fn go_forward(&self, session_id: &str) {
        let _ = self.tx.send(CdpReq::HistoryStep {
            session_id: session_id.to_string(),
            delta: 1,
        });
    }

    pub fn resize(&self, session_id: &str, width: u32, height: u32, dpr: f32) {
        self.send_session(
            session_id,
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width.max(1),
                "height": height.max(1),
                "deviceScaleFactor": dpr.max(1.0),
                "mobile": false,
            }),
        );
    }

    pub fn reattach_framebuffer(&self, session_id: &str, slot_bytes: usize, slots: u32) {
        let _ = self.tx.send(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: "Blood.attachFramebuffer".into(),
            params: json!({
                "slotBytes": slot_bytes,
                "slots": slots,
                "minIntervalMs": 8,
            }),
            tag: ReplyTag::AttachFramebuffer {
                session_id: session_id.to_string(),
            },
        });
    }

    pub fn detach_framebuffer(&self, session_id: &str) {
        self.send_session(session_id, "Blood.detachFramebuffer", json!({}));
    }

    pub fn ack_framebuffer(&self, session_id: &str, seq: u64) {
        self.send_session(session_id, "Blood.framebufferAck", json!({ "seq": seq }));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_mouse(
        &self,
        session_id: &str,
        kind: &str,
        x: f32,
        y: f32,
        button: &str,
        buttons: u16,
        click_count: i32,
        modifiers: u64,
    ) {
        self.send_session(
            session_id,
            "Input.dispatchMouseEvent",
            json!({
                "type": kind,
                "x": x,
                "y": y,
                "button": button,
                "buttons": buttons,
                "clickCount": click_count,
                "modifiers": modifiers,
            }),
        );
    }

    pub fn dispatch_wheel(
        &self,
        session_id: &str,
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
        modifiers: u64,
    ) {
        self.send_session(
            session_id,
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "button": "none",
                "buttons": 0,
                "deltaX": delta_x,
                "deltaY": delta_y,
                "modifiers": modifiers,
            }),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_key(
        &self,
        session_id: &str,
        kind: &str,
        key: &str,
        code: &str,
        vk: u32,
        text: &str,
        modifiers: u64,
        repeat: bool,
    ) {
        self.send_session(
            session_id,
            "Input.dispatchKeyEvent",
            json!({
                "type": kind,
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": vk,
                "text": text,
                "modifiers": modifiers,
                "autoRepeat": repeat,
            }),
        );
    }

    pub fn insert_text(&self, session_id: &str, text: &str) {
        self.send_session(session_id, "Input.insertText", json!({ "text": text }));
    }

    pub fn copy_selection(&self, session_id: &str) {
        let _ = self.tx.send(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: "Runtime.evaluate".into(),
            params: json!({
                "expression": "(() => { const a = document.activeElement; if (a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA') && a.selectionStart != null && a.selectionEnd != null && a.selectionEnd > a.selectionStart) return a.value.slice(a.selectionStart, a.selectionEnd); return window.getSelection ? String(window.getSelection()) : ''; })()",
                "returnByValue": true,
            }),
            tag: ReplyTag::CopySelection,
        });
    }

    pub fn eval_console(&self, session_id: &str, expression: &str) {
        let _ = self.tx.send(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: "Runtime.evaluate".into(),
            params: json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": false,
            }),
            tag: ReplyTag::ConsoleEval {
                session_id: session_id.to_string(),
            },
        });
    }

    pub fn handle_js_dialog(&self, session_id: &str, accept: bool, prompt_text: Option<&str>) {
        let mut params = json!({ "accept": accept });
        if let Some(t) = prompt_text {
            params["promptText"] = json!(t);
        }
        self.send_session(session_id, "Page.handleJavaScriptDialog", params);
    }

    fn send_session(&self, session_id: &str, method: &str, params: Value) {
        let _ = self.tx.send(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: method.into(),
            params,
            tag: ReplyTag::Ignore,
        });
    }
}

impl Drop for BloodClient {
    fn drop(&mut self) {
        let _ = self.tx.send(CdpReq::Shutdown);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum CdpTransport {
    #[cfg(unix)]
    Pipe {
        rx: File,
        tx: Option<File>,
        rx_buf: Vec<u8>,
    },
    #[cfg(not(unix))]
    WebSocket(tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>),
}

enum ReadFrame {
    Text(String),
    WouldBlock,
    Closed,
    Error(String),
}

impl CdpTransport {
    fn send_text(&mut self, text: &str) {
        match self {
            #[cfg(unix)]
            CdpTransport::Pipe { tx, .. } => {
                if let Some(f) = tx.as_mut() {
                    let _ = f.write_all(text.as_bytes());
                    let _ = f.write_all(&[0u8]);
                }
            }
            #[cfg(not(unix))]
            CdpTransport::WebSocket(ws) => {
                let _ = ws.send(Message::Text(text.into()));
            }
        }
    }

    fn close(&mut self) {
        match self {
            #[cfg(unix)]
            CdpTransport::Pipe { tx, .. } => {
                *tx = None;
            }
            #[cfg(not(unix))]
            CdpTransport::WebSocket(ws) => {
                let _ = ws.close(None);
            }
        }
    }

    fn read_next(&mut self) -> ReadFrame {
        match self {
            #[cfg(unix)]
            CdpTransport::Pipe { rx, rx_buf, .. } => {
                if let Some(pos) = rx_buf.iter().position(|&b| b == 0) {
                    let msg = String::from_utf8_lossy(&rx_buf[..pos]).into_owned();
                    rx_buf.drain(..=pos);
                    return ReadFrame::Text(msg);
                }
                let mut pfd = libc::pollfd {
                    fd: rx.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ready = unsafe { libc::poll(&mut pfd, 1, 1) };
                if ready < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        return ReadFrame::WouldBlock;
                    }
                    return ReadFrame::Error(err.to_string());
                }
                if ready == 0 {
                    return ReadFrame::WouldBlock;
                }
                let mut tmp = [0u8; 8192];
                loop {
                    match rx.read(&mut tmp) {
                        Ok(0) => {
                            if rx_buf.is_empty() {
                                return ReadFrame::Closed;
                            }
                            break;
                        }
                        Ok(n) => {
                            rx_buf.extend_from_slice(&tmp[..n]);
                            if rx_buf.contains(&0) {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return ReadFrame::Error(e.to_string()),
                    }
                }
                if let Some(pos) = rx_buf.iter().position(|&b| b == 0) {
                    let msg = String::from_utf8_lossy(&rx_buf[..pos]).into_owned();
                    rx_buf.drain(..=pos);
                    ReadFrame::Text(msg)
                } else {
                    ReadFrame::WouldBlock
                }
            }
            #[cfg(not(unix))]
            CdpTransport::WebSocket(ws) => match ws.read() {
                Ok(Message::Text(text)) => ReadFrame::Text(text.to_string()),
                Ok(Message::Close(_)) => ReadFrame::Closed,
                Ok(_) => ReadFrame::WouldBlock,
                Err(tungstenite::Error::Io(ref e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    ReadFrame::WouldBlock
                }
                Err(e) => ReadFrame::Error(e.to_string()),
            },
        }
    }
}

fn cdp_loop(
    transport: CdpTransport,
    req_rx: Receiver<CdpReq>,
    ev_tx: Sender<EngineEvent>,
    repaint_ctx: egui::Context,
) {
    let mut wire = Wire {
        transport,
        next_id: 1,
        pending: HashMap::new(),
    };
    let mut known_targets: HashMap<String, bool> = HashMap::new();

    // Watch targets so we get title/URL updates and window.open() popups.
    wire.send(
        None,
        "Target.setDiscoverTargets",
        json!({ "discover": true }),
        ReplyTag::Ignore,
    );

    loop {
        // 1. Drain outbound UI requests.
        while let Ok(req) = req_rx.try_recv() {
            match req {
                CdpReq::Shutdown => {
                    wire.transport.close();
                    return;
                }
                CdpReq::CreateTab {
                    tab_id,
                    url,
                    slot_bytes,
                    slots,
                    width,
                    height,
                    dpr,
                    dark,
                } => {
                    wire.send(
                        None,
                        "Target.createTarget",
                        json!({ "url": "about:blank" }),
                        ReplyTag::CreateTarget {
                            tab_id,
                            url,
                            slot_bytes,
                            slots,
                            width,
                            height,
                            dpr,
                            dark,
                        },
                    );
                }
                CdpReq::AttachExistingTarget {
                    tab_id,
                    target_id,
                    slot_bytes,
                    slots,
                    width,
                    height,
                    dpr,
                    dark,
                } => {
                    known_targets.insert(target_id.clone(), true);
                    wire.send(
                        None,
                        "Target.attachToTarget",
                        json!({ "targetId": target_id, "flatten": true }),
                        ReplyTag::AttachTarget {
                            tab_id,
                            target_id,
                            url: None,
                            slot_bytes,
                            slots,
                            width,
                            height,
                            dpr,
                            dark,
                        },
                    );
                }
                CdpReq::CloseTab {
                    session_id,
                    target_id,
                } => {
                    if !session_id.is_empty() {
                        wire.send(
                            Some(&session_id),
                            "Blood.detachFramebuffer",
                            json!({}),
                            ReplyTag::Ignore,
                        );
                    }
                    known_targets.remove(&target_id);
                    wire.send(
                        None,
                        "Target.closeTarget",
                        json!({ "targetId": target_id }),
                        ReplyTag::Ignore,
                    );
                }
                CdpReq::Command {
                    session_id,
                    method,
                    params,
                    tag,
                } => {
                    wire.send(session_id.as_deref(), &method, params, tag);
                }
                CdpReq::HistoryStep { session_id, delta } => {
                    let sid = session_id.clone();
                    wire.send(
                        Some(&sid),
                        "Page.getNavigationHistory",
                        json!({}),
                        ReplyTag::HistoryStep { session_id, delta },
                    );
                }
            }
        }

        // 2. Drain all ready incoming CDP messages before returning to outbound requests.
        let mut woke_any = false;
        let mut drained = 0usize;
        while drained < 32 {
            match wire.transport.read_next() {
                ReadFrame::Text(text) => {
                    drained += 1;
                    let Ok(val) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if let Some(id) = val.get("id").and_then(|v| v.as_u64()) {
                        if let Some(tag) = wire.pending.remove(&id) {
                            if let Some(err) = val.get("error") {
                                let msg = err
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("CDP error");
                                match tag {
                                    ReplyTag::Navigate { session_id, url } => {
                                        let lower = msg.to_ascii_lowercase();
                                        if lower.contains("crash")
                                            || lower.contains("session")
                                            || lower.contains("detached")
                                            || lower.contains("target")
                                        {
                                            let _ = ev_tx.send(EngineEvent::TargetCrashed {
                                                session_id,
                                                retry_url: Some(url),
                                            });
                                        } else {
                                            let _ = ev_tx.send(EngineEvent::NavigationFailed {
                                                session_id,
                                                url,
                                                error: msg.to_string(),
                                            });
                                        }
                                    }
                                    _ => {
                                        let _ = ev_tx.send(EngineEvent::Error(msg.to_string()));
                                    }
                                }
                                woke_any = true;
                                continue;
                            }
                            let res = val.get("result").cloned().unwrap_or(Value::Null);
                            match tag {
                                ReplyTag::Ignore => {}
                                ReplyTag::CreateTarget {
                                    tab_id,
                                    url,
                                    slot_bytes,
                                    slots,
                                    width,
                                    height,
                                    dpr,
                                    dark,
                                } => {
                                    if let Some(tid) = res.get("targetId").and_then(|v| v.as_str())
                                    {
                                        known_targets.insert(tid.to_string(), true);
                                        wire.send(
                                            None,
                                            "Target.attachToTarget",
                                            json!({ "targetId": tid, "flatten": true }),
                                            ReplyTag::AttachTarget {
                                                tab_id,
                                                target_id: tid.to_string(),
                                                url: Some(url),
                                                slot_bytes,
                                                slots,
                                                width,
                                                height,
                                                dpr,
                                                dark,
                                            },
                                        );
                                    }
                                }
                                ReplyTag::AttachTarget {
                                    tab_id,
                                    target_id,
                                    url,
                                    slot_bytes,
                                    slots,
                                    width,
                                    height,
                                    dpr,
                                    dark,
                                } => {
                                    if let Some(sid) = res.get("sessionId").and_then(|v| v.as_str())
                                    {
                                        wire.send(
                                            Some(sid),
                                            "Page.enable",
                                            json!({}),
                                            ReplyTag::Ignore,
                                        );
                                        wire.send(
                                            Some(sid),
                                            "Runtime.enable",
                                            json!({}),
                                            ReplyTag::Ignore,
                                        );
                                        wire.send(
                                            Some(sid),
                                            "Emulation.setDeviceMetricsOverride",
                                            json!({
                                                "width": width.max(1),
                                                "height": height.max(1),
                                                "deviceScaleFactor": dpr.max(1.0),
                                                "mobile": false,
                                            }),
                                            ReplyTag::Ignore,
                                        );
                                        if dark {
                                            wire.send(
                                                Some(sid),
                                                "Emulation.setEmulatedMedia",
                                                json!({
                                                    "features": [{ "name": "prefers-color-scheme", "value": "dark" }]
                                                }),
                                                ReplyTag::Ignore,
                                            );
                                        }
                                        wire.send(
                                            Some(sid),
                                            "Blood.attachFramebuffer",
                                            json!({
                                                "slotBytes": slot_bytes,
                                                "slots": slots,
                                                "minIntervalMs": 8,
                                            }),
                                            ReplyTag::AttachFramebuffer {
                                                session_id: sid.to_string(),
                                            },
                                        );
                                        if let Some(u) = url {
                                            if !u.is_empty() && u != "about:blank" {
                                                wire.send(
                                                    Some(sid),
                                                    "Page.navigate",
                                                    json!({ "url": u }),
                                                    ReplyTag::Navigate {
                                                        session_id: sid.to_string(),
                                                        url: u,
                                                    },
                                                );
                                            }
                                        }
                                        let _ = ev_tx.send(EngineEvent::TabAttached {
                                            tab_id,
                                            target_id,
                                            session_id: sid.to_string(),
                                        });
                                        woke_any = true;
                                    }
                                }
                                ReplyTag::AttachFramebuffer { session_id } => {
                                    if let Some(path) = res.get("path").and_then(|v| v.as_str()) {
                                        let slot_bytes = res
                                            .get("slotBytes")
                                            .and_then(|v| v.as_u64())
                                            .unwrap_or(0) as usize;
                                        let slots = res
                                            .get("slots")
                                            .and_then(|v| v.as_u64())
                                            .unwrap_or(2) as u32;
                                        let _ = ev_tx.send(EngineEvent::FramebufferAttached {
                                            session_id,
                                            path: path.to_string(),
                                            slot_bytes,
                                            slots,
                                        });
                                        woke_any = true;
                                    }
                                }
                                ReplyTag::HistoryStep { session_id, delta } => {
                                    let cur = res
                                        .get("currentIndex")
                                        .and_then(|v| v.as_i64())
                                        .unwrap_or(0);
                                    let entries = res
                                        .get("entries")
                                        .and_then(|v| v.as_array())
                                        .cloned()
                                        .unwrap_or_default();
                                    let want = cur + delta as i64;
                                    if want >= 0 && (want as usize) < entries.len() {
                                        if let Some(entry_id) = entries[want as usize]
                                            .get("id")
                                            .and_then(|v| v.as_i64())
                                        {
                                            wire.send(
                                                Some(&session_id),
                                                "Page.navigateToHistoryEntry",
                                                json!({ "entryId": entry_id }),
                                                ReplyTag::Ignore,
                                            );
                                        }
                                    }
                                }
                                ReplyTag::Navigate { session_id, url } => {
                                    if let Some(err) = res
                                        .get("errorText")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        let _ = ev_tx.send(EngineEvent::NavigationFailed {
                                            session_id,
                                            url,
                                            error: err.to_string(),
                                        });
                                        woke_any = true;
                                    }
                                }
                                ReplyTag::ConsoleEval { session_id } => {
                                    let entry = if let Some(ex) = res.get("exceptionDetails") {
                                        ConsoleEntry {
                                            level: ConsoleLevel::Error,
                                            text: format_exception(ex),
                                        }
                                    } else {
                                        ConsoleEntry {
                                            level: ConsoleLevel::Result,
                                            text: format_remote_object(
                                                res.get("result").unwrap_or(&Value::Null),
                                            ),
                                        }
                                    };
                                    let _ = ev_tx.send(EngineEvent::ConsoleLog {
                                        session_id,
                                        entry,
                                    });
                                    woke_any = true;
                                }
                                ReplyTag::CopySelection => {
                                    if let Some(text) =
                                        res.pointer("/result/value").and_then(|v| v.as_str())
                                    {
                                        if !text.is_empty() {
                                            let _ = ev_tx.send(EngineEvent::ClipboardText {
                                                text: text.to_string(),
                                            });
                                            woke_any = true;
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(method) = val.get("method").and_then(|v| v.as_str()) {
                        let sid = val
                            .get("sessionId")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let params = val.get("params").cloned().unwrap_or(Value::Null);
                        if handle_event(method, sid, params, &mut known_targets, &ev_tx) {
                            woke_any = true;
                        }
                    }
                    // Keep draining ready messages without starving outbound commands.
                }
                ReadFrame::Closed => return,
                ReadFrame::WouldBlock => break,
                ReadFrame::Error(e) => {
                    let _ = ev_tx.send(EngineEvent::Error(format!("CDP connection closed: {e}")));
                    repaint_ctx.request_repaint();
                    return;
                }
            }
        }
        if woke_any {
            repaint_ctx.request_repaint();
        }
    }
}

struct Wire {
    transport: CdpTransport,
    next_id: u64,
    pending: HashMap<u64, ReplyTag>,
}

impl Wire {
    fn send(&mut self, session_id: Option<&str>, method: &str, params: Value, tag: ReplyTag) {
        let id = self.next_id;
        self.next_id += 1;
        if !matches!(tag, ReplyTag::Ignore) {
            self.pending.insert(id, tag);
        }
        let mut obj = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            obj["sessionId"] = json!(sid);
        }
        self.transport.send_text(&obj.to_string());
    }
}

fn handle_event(
    method: &str,
    session_id: String,
    p: Value,
    known_targets: &mut HashMap<String, bool>,
    ev_tx: &Sender<EngineEvent>,
) -> bool {
    match method {
        "Blood.framebufferReady" => {
            let f = FrameReady {
                session_id,
                seq: p.get("seq").and_then(|v| v.as_u64()).unwrap_or(0),
                overflow: p.get("overflow").and_then(|v| v.as_bool()).unwrap_or(false),
                required_bytes: p
                    .get("requiredBytes")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize,
                offset: p.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
                byte_length: p.get("byteLength").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
                width: p.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
                height: p.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
                device_scale_factor: p
                    .get("deviceScaleFactor")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(1.0) as f32,
                viewport_width: p
                    .get("viewportWidth")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32,
                viewport_height: p
                    .get("viewportHeight")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32,
                scroll_x: p.get("scrollX").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                scroll_y: p.get("scrollY").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                content_width: p
                    .get("contentWidth")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32,
                content_height: p
                    .get("contentHeight")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32,
                cursor: p
                    .get("cursor")
                    .and_then(|v| v.as_str())
                    .unwrap_or("default")
                    .to_string(),
                hover_url: p
                    .get("hoverUrl")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                caret: p.get("caret").and_then(|c| {
                    Some(CaretRect {
                        x: c.get("x")?.as_f64()? as f32,
                        y: c.get("y")?.as_f64()? as f32,
                        h: c.get("h")?.as_f64()? as f32,
                    })
                }),
            };
            let _ = ev_tx.send(EngineEvent::FrameReady(f));
            true
        }
        "Blood.pointerState" => {
            let cursor = p
                .get("cursor")
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string();
            let hover_url = p
                .get("hoverUrl")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let _ = ev_tx.send(EngineEvent::PointerState {
                session_id,
                cursor,
                hover_url,
            });
            true
        }
        "Target.targetCreated" => {
            let info = p.get("targetInfo").unwrap_or(&Value::Null);
            let kind = info.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let tid = info
                .get("targetId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let has_opener = info.get("openerId").and_then(|v| v.as_str()).is_some();
            if kind == "page" && has_opener && !tid.is_empty() && !known_targets.contains_key(&tid)
            {
                known_targets.insert(tid.clone(), true);
                let _ = ev_tx.send(EngineEvent::PopupCreated {
                    target_id: tid,
                    url: info
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    title: info
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                });
                return true;
            }
            false
        }
        "Target.targetInfoChanged" => {
            let info = p.get("targetInfo").unwrap_or(&Value::Null);
            if let Some(tid) = info.get("targetId").and_then(|v| v.as_str()) {
                let _ = ev_tx.send(EngineEvent::TargetInfo {
                    target_id: tid.to_string(),
                    url: info
                        .get("url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    title: info
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                });
                return true;
            }
            false
        }
        "Inspector.targetCrashed" => {
            if !session_id.is_empty() {
                let _ = ev_tx.send(EngineEvent::TargetCrashed {
                    session_id,
                    retry_url: None,
                });
                return true;
            }
            false
        }
        "Target.detachedFromTarget" => {
            let sid = p
                .get("sessionId")
                .and_then(|v| v.as_str())
                .unwrap_or(&session_id);
            if !sid.is_empty() {
                let _ = ev_tx.send(EngineEvent::TargetCrashed {
                    session_id: sid.to_string(),
                    retry_url: None,
                });
                return true;
            }
            false
        }
        "Target.targetDestroyed" => {
            if let Some(tid) = p.get("targetId").and_then(|v| v.as_str()) {
                known_targets.remove(tid);
                let _ = ev_tx.send(EngineEvent::TargetClosed {
                    target_id: tid.to_string(),
                });
                return true;
            }
            false
        }
        "Page.frameStartedLoading" => {
            let _ = ev_tx.send(EngineEvent::LoadingChanged {
                session_id,
                loading: true,
            });
            true
        }
        "Page.frameStoppedLoading" | "Page.loadEventFired" => {
            let _ = ev_tx.send(EngineEvent::LoadingChanged {
                session_id,
                loading: false,
            });
            true
        }
        "Page.frameNavigated" => {
            let frame = p.get("frame").unwrap_or(&Value::Null);
            if frame.get("parentId").is_none() {
                if let Some(url) = frame.get("url").and_then(|v| v.as_str()) {
                    let _ = ev_tx.send(EngineEvent::Navigated {
                        session_id,
                        url: url.to_string(),
                    });
                    return true;
                }
            }
            false
        }
        "Page.navigatedWithinDocument" => {
            if let Some(url) = p.get("url").and_then(|v| v.as_str()) {
                let _ = ev_tx.send(EngineEvent::Navigated {
                    session_id,
                    url: url.to_string(),
                });
                return true;
            }
            false
        }
        "Runtime.consoleAPICalled" => {
            let kind = p.get("type").and_then(|v| v.as_str()).unwrap_or("log");
            let level = match kind {
                "warning" | "warn" => ConsoleLevel::Warn,
                "error" | "assert" => ConsoleLevel::Error,
                "info" => ConsoleLevel::Info,
                _ => ConsoleLevel::Log,
            };
            let text = p
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(format_remote_object)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            if !text.is_empty() {
                let _ = ev_tx.send(EngineEvent::ConsoleLog {
                    session_id,
                    entry: ConsoleEntry { level, text },
                });
                return true;
            }
            false
        }
        "Runtime.exceptionThrown" => {
            let text = format_exception(p.get("exceptionDetails").unwrap_or(&Value::Null));
            let _ = ev_tx.send(EngineEvent::ConsoleLog {
                session_id,
                entry: ConsoleEntry {
                    level: ConsoleLevel::Error,
                    text,
                },
            });
            true
        }
        "Page.javascriptDialogOpening" => {
            let _ = ev_tx.send(EngineEvent::JsDialog(JsDialog {
                session_id,
                dialog_type: p
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("alert")
                    .to_string(),
                message: p
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                default_prompt: p
                    .get("defaultPrompt")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            }));
            true
        }
        _ => false,
    }
}

fn format_remote_object(v: &Value) -> String {
    if let Some(val) = v.get("value") {
        if let Some(s) = val.as_str() {
            return s.to_string();
        }
        return val.to_string();
    }
    if let Some(desc) = v.get("description").and_then(|d| d.as_str()) {
        return desc.to_string();
    }
    v.get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("undefined")
        .to_string()
}

fn format_exception(ex: &Value) -> String {
    let head = ex
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("Uncaught exception");
    let detail = ex
        .pointer("/exception/description")
        .and_then(|v| v.as_str())
        .or_else(|| ex.pointer("/exception/value").and_then(|v| v.as_str()))
        .unwrap_or("");
    if detail.is_empty() || head.contains(detail) {
        head.to_string()
    } else {
        format!("{head}: {detail}")
    }
}

#[cfg(unix)]
fn make_pipe() -> Result<(RawFd, RawFd), String> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(format!("pipe: {}", std::io::Error::last_os_error()));
    }
    for fd in fds {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return Err(format!("fcntl FD_CLOEXEC: {err}"));
        }
    }
    Ok((fds[0], fds[1]))
}

#[cfg(unix)]
fn clear_cloexec(fd: RawFd) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn set_nonblocking(fd: RawFd) -> Result<(), String> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(format!(
            "fcntl O_NONBLOCK: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn pipe_transport_attaches_framebuffer_and_evaluates_console() {
        let bin = PathBuf::from("../../stage/bin/blood-browser");
        if !bin.exists() {
            return;
        }
        let ctx = egui::Context::default();
        let client = BloodClient::launch(bin, None, ctx).expect("launch over pipe");
        client.create_tab(
            1,
            "data:text/html,<script>console.log('hi-pipe')</script><body style='background:rgb(10,200,30)'>ok</body>".into(),
            512 * 1024,
            3,
            320,
            240,
            1.0,
            false,
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut sid = String::new();
        let mut got_fb_attach = false;
        let mut got_frame = false;
        let mut got_console_log = false;
        let mut got_repl_result = false;
        let mut sent_repl = false;

        while Instant::now() < deadline {
            for ev in client.drain_events() {
                match ev {
                    EngineEvent::TabAttached { session_id, .. } => {
                        sid = session_id;
                    }
                    EngineEvent::FramebufferAttached { path, .. } => {
                        assert!(std::path::Path::new(&path).exists());
                        got_fb_attach = true;
                    }
                    EngineEvent::FrameReady(f) if !f.overflow => {
                        got_frame = true;
                        client.ack_framebuffer(&f.session_id, f.seq);
                    }
                    EngineEvent::ConsoleLog { entry, .. } => {
                        if entry.text.contains("hi-pipe") {
                            got_console_log = true;
                        }
                        if entry.level == ConsoleLevel::Result && entry.text == "42" {
                            got_repl_result = true;
                        }
                    }
                    EngineEvent::Error(e) => panic!("unexpected CDP error: {e}"),
                    _ => {}
                }
            }
            if !sent_repl && !sid.is_empty() && got_frame {
                client.eval_console(&sid, "6 * 7");
                sent_repl = true;
            }
            if got_fb_attach && got_frame && got_console_log && got_repl_result {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        assert!(got_fb_attach, "expected FramebufferAttached over pipe");
        assert!(got_frame, "expected FrameReady over pipe");
        assert!(got_console_log, "expected Runtime.consoleAPICalled log");
        assert!(got_repl_result, "expected REPL eval result 42");
    }
}

#[cfg(not(unix))]
fn pick_free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

#[cfg(not(unix))]
#[derive(Deserialize)]
struct VersionResp {
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: String,
}

#[cfg(not(unix))]
fn wait_for_cdp(port: u16, child: &mut Child) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let mut err = String::new();
            if let Some(mut s) = child.stderr.take() {
                let _ = s.read_to_string(&mut err);
            }
            return Err(format!(
                "blood-browser exited early ({status}): {}",
                err.trim()
            ));
        }
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let req = format!(
                "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_ok() {
                let mut raw = Vec::new();
                if stream.read_to_end(&mut raw).is_ok() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        if let Ok(v) = serde_json::from_slice::<VersionResp>(&raw[pos + 4..]) {
                            return Ok(v.ws_url);
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    Err("timed out waiting for blood-browser CDP server".into())
}
