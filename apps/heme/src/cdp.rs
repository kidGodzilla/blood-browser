use std::collections::HashMap;
use std::io::{Read, Write};
#[cfg(not(unix))]
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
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
    /// The engine could not create or attach the tab's page.
    TabFailed {
        tab_id: u64,
        error: String,
    },
    /// The engine could not give the page a framebuffer.
    FramebufferFailed {
        session_id: String,
        error: String,
    },
    /// The engine process went away; nothing further arrives from this client.
    EngineExited,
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

/// Largest frame edge, in device pixels, that Heme uploads as one GPU texture.
pub const MAX_FRAME_EDGE: u32 = 8192;

/// How long the engine gets to exit by itself, so that it removes its framebuffer files.
const EXIT_GRACE: Duration = Duration::from_millis(1500);

/// A single CDP message larger than this means the stream is corrupt.
#[cfg(unix)]
const MAX_MESSAGE_BYTES: usize = 256 * 1024 * 1024;

/// Returns the selected text, never from a password field.
const SELECTION_JS: &str = r#"(cut) => {
  const a = document.activeElement;
  if (a && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA')) {
    if (a.type === 'password') return '';
    const from = a.selectionStart, to = a.selectionEnd;
    if (from != null && to != null && to > from) {
      const text = a.value.slice(from, to);
      if (cut && !a.readOnly && !a.disabled) {
        a.setRangeText('', from, to, 'start');
        a.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteByCut' }));
      }
      return text;
    }
  }
  const text = window.getSelection ? String(window.getSelection()) : '';
  if (cut && text && a && a.isContentEditable) document.execCommand('delete');
  return text;
}"#;

fn attach_framebuffer_params(slot_bytes: usize, slots: u32) -> Value {
    json!({
        "slotBytes": slot_bytes,
        "slots": slots,
        "minIntervalMs": 8,
        "maxWidth": MAX_FRAME_EDGE,
        "maxHeight": MAX_FRAME_EDGE,
    })
}

pub struct BloodClient {
    child: Child,
    tx: Sender<CdpReq>,
    rx: Receiver<EngineEvent>,
    /// Wakes the transport thread out of `poll` when a request is queued.
    #[cfg(unix)]
    wake: File,
}

impl BloodClient {
    #[cfg(unix)]
    pub fn launch(
        binary: PathBuf,
        user_data_dir: Option<PathBuf>,
        repaint_ctx: egui::Context,
    ) -> Result<Self, String> {
        let (c_read, p_write) = make_pipe()?;
        let (p_read, c_write) = match make_pipe() {
            Ok(pair) => pair,
            Err(e) => {
                unsafe {
                    libc::close(c_read);
                    libc::close(p_write);
                }
                return Err(e);
            }
        };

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

        let mut child = match cmd.spawn() {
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
        // From here the child is reaped by `Drop` if anything fails.
        let (tx, req_rx) = mpsc::channel::<CdpReq>();
        let (ev_tx, rx) = mpsc::channel::<EngineEvent>();
        let wake_fds = make_pipe().and_then(|(r, w)| {
            let (r, w) = unsafe { (File::from_raw_fd(r), File::from_raw_fd(w)) };
            set_nonblocking(rx_file.as_raw_fd())?;
            set_nonblocking(tx_file.as_raw_fd())?;
            set_nonblocking(r.as_raw_fd())?;
            set_nonblocking(w.as_raw_fd())?;
            Ok((r, w))
        });
        let (wake_rx, wake) = match wake_fds {
            Ok(pair) => pair,
            Err(e) => {
                drop(tx_file);
                reap(&mut child);
                return Err(e);
            }
        };
        let transport = CdpTransport::Pipe {
            rx: rx_file,
            tx: Some(tx_file),
            wake: wake_rx,
            framer: Framer::default(),
            out: Vec::new(),
            out_head: 0,
        };

        let client = Self {
            child,
            tx,
            rx,
            wake,
        };
        thread::Builder::new()
            .name("heme-cdp".into())
            .spawn(move || cdp_loop(transport, req_rx, ev_tx, repaint_ctx))
            .map_err(|e| format!("spawn cdp thread: {e}"))?;
        Ok(client)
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

        let ws = match tungstenite::connect(&ws_url) {
            Ok((ws, _)) => ws,
            Err(e) => {
                reap(&mut child);
                return Err(format!("ws connect: {e}"));
            }
        };
        if let tungstenite::stream::MaybeTlsStream::Plain(ref stream) = ws.get_ref() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
        }

        let (tx, req_rx) = mpsc::channel::<CdpReq>();
        let (ev_tx, rx) = mpsc::channel::<EngineEvent>();
        let transport = CdpTransport::WebSocket(ws);

        if let Err(e) = thread::Builder::new()
            .name("heme-cdp".into())
            .spawn(move || cdp_loop(transport, req_rx, ev_tx, repaint_ctx))
        {
            reap(&mut child);
            return Err(format!("spawn cdp thread: {e}"));
        }

        Ok(Self { child, tx, rx })
    }

    pub fn child_pid(&self) -> u32 {
        self.child.id()
    }

    fn request(&self, req: CdpReq) {
        let _ = self.tx.send(req);
        // A full pipe already holds a wake-up.
        #[cfg(unix)]
        let _ = (&self.wake).write(&[1]);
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
        self.request(CdpReq::CreateTab {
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
        self.request(CdpReq::AttachExistingTarget {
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
        self.request(CdpReq::CloseTab {
            session_id,
            target_id,
        });
    }

    pub fn navigate(&self, session_id: &str, url: &str) {
        self.request(CdpReq::Command {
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
        self.request(CdpReq::HistoryStep {
            session_id: session_id.to_string(),
            delta: -1,
        });
    }

    pub fn go_forward(&self, session_id: &str) {
        self.request(CdpReq::HistoryStep {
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
        self.request(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: "Blood.attachFramebuffer".into(),
            params: attach_framebuffer_params(slot_bytes, slots),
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

    /// Put the page's selected text on the clipboard; `cut` also removes it from an editable field.
    pub fn copy_selection(&self, session_id: &str, cut: bool) {
        self.request(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: "Runtime.evaluate".into(),
            params: json!({
                "expression": format!("({SELECTION_JS})({cut})"),
                "returnByValue": true,
            }),
            tag: ReplyTag::CopySelection,
        });
    }

    pub fn eval_console(&self, session_id: &str, expression: &str) {
        self.request(CdpReq::Command {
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
        self.request(CdpReq::Command {
            session_id: Some(session_id.to_string()),
            method: method.into(),
            params,
            tag: ReplyTag::Ignore,
        });
    }
}

impl Drop for BloodClient {
    fn drop(&mut self) {
        // Closing the pipe asks the engine to exit, which removes its framebuffer files;
        // killing it outright leaves them in the temporary directory.
        self.request(CdpReq::Shutdown);
        #[cfg(unix)]
        {
            let deadline = Instant::now() + EXIT_GRACE;
            while Instant::now() < deadline {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        reap(&mut self.child);
    }
}

fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Splits the pipe's byte stream into NUL-terminated CDP messages.
#[cfg(unix)]
#[derive(Default)]
struct Framer {
    buf: Vec<u8>,
    /// Start of the bytes not yet handed out.
    head: usize,
    /// Bytes before this hold no terminator.
    scanned: usize,
}

#[cfg(unix)]
impl Framer {
    fn push(&mut self, bytes: &[u8]) {
        if self.head > 0 && self.head * 2 >= self.buf.len() {
            self.buf.drain(..self.head);
            self.scanned -= self.head;
            self.head = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    fn next(&mut self) -> Option<String> {
        let rel = self.buf[self.scanned..].iter().position(|&b| b == 0);
        let Some(rel) = rel else {
            self.scanned = self.buf.len();
            return None;
        };
        let end = self.scanned + rel;
        let msg = String::from_utf8_lossy(&self.buf[self.head..end]).into_owned();
        self.head = end + 1;
        self.scanned = self.head;
        if self.head == self.buf.len() {
            self.buf.clear();
            self.head = 0;
            self.scanned = 0;
        }
        Some(msg)
    }

    fn pending(&self) -> usize {
        self.buf.len() - self.head
    }
}

enum CdpTransport {
    #[cfg(unix)]
    Pipe {
        rx: File,
        tx: Option<File>,
        wake: File,
        framer: Framer,
        /// Bytes the engine has not taken yet. Writing never blocks: an engine that is
        /// itself blocked writing events would otherwise deadlock with this thread.
        out: Vec<u8>,
        out_head: usize,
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
    /// False once the engine no longer takes input.
    fn send_text(&mut self, text: &str) -> bool {
        match self {
            #[cfg(unix)]
            CdpTransport::Pipe {
                tx, out, out_head, ..
            } => {
                if tx.is_none() || out.len() - *out_head > MAX_MESSAGE_BYTES {
                    return false;
                }
                out.extend_from_slice(text.as_bytes());
                out.push(0);
                self.flush()
            }
            #[cfg(not(unix))]
            CdpTransport::WebSocket(ws) => match ws.send(Message::Text(text.into())) {
                Ok(()) => true,
                Err(tungstenite::Error::Io(ref e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    true
                }
                Err(_) => false,
            },
        }
    }

    /// Hand the engine as much queued output as it takes now. False once it takes none.
    fn flush(&mut self) -> bool {
        match self {
            #[cfg(unix)]
            CdpTransport::Pipe {
                tx, out, out_head, ..
            } => {
                let Some(f) = tx.as_mut() else {
                    return false;
                };
                while *out_head < out.len() {
                    match f.write(&out[*out_head..]) {
                        Ok(0) => return false,
                        Ok(n) => *out_head += n,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => return false,
                    }
                }
                out.clear();
                *out_head = 0;
                true
            }
            #[cfg(not(unix))]
            CdpTransport::WebSocket(_) => true,
        }
    }

    /// Sleep until the engine or the UI has something for the transport thread.
    fn wait(&mut self) {
        match self {
            #[cfg(unix)]
            CdpTransport::Pipe {
                rx,
                wake,
                tx,
                out,
                out_head,
                ..
            } => {
                let unsent = *out_head < out.len();
                let mut fds = [
                    libc::pollfd {
                        fd: rx.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        // poll skips a negative descriptor.
                        fd: tx.as_ref().filter(|_| unsent).map_or(-1, |f| f.as_raw_fd()),
                        events: libc::POLLOUT,
                        revents: 0,
                    },
                ];
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), 3, 1000) };
                if ready > 0 && fds[1].revents != 0 {
                    let mut sink = [0u8; 256];
                    while matches!(wake.read(&mut sink), Ok(n) if n > 0) {}
                }
            }
            // `read_next` already waits on the socket's read timeout.
            #[cfg(not(unix))]
            CdpTransport::WebSocket(_) => {}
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
            CdpTransport::Pipe { rx, framer, .. } => loop {
                if let Some(msg) = framer.next() {
                    return ReadFrame::Text(msg);
                }
                if framer.pending() > MAX_MESSAGE_BYTES {
                    return ReadFrame::Error("oversized CDP message".into());
                }
                let mut tmp = [0u8; 65536];
                match rx.read(&mut tmp) {
                    // A message cut short by the engine's exit is dropped with it.
                    Ok(0) => return ReadFrame::Closed,
                    Ok(n) => framer.push(&tmp[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        return ReadFrame::WouldBlock
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return ReadFrame::Error(e.to_string()),
                }
            },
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
        broken: false,
    };
    let engine_exited = |ev_tx: &Sender<EngineEvent>| {
        let _ = ev_tx.send(EngineEvent::EngineExited);
        repaint_ctx.request_repaint();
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
        if !wire.transport.flush() {
            wire.broken = true;
        }
        // 1. Drain outbound UI requests.
        loop {
            let req = match req_rx.try_recv() {
                Ok(req) => req,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => CdpReq::Shutdown,
            };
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

        if wire.broken {
            engine_exited(&ev_tx);
            return;
        }

        // 2. Drain all ready incoming CDP messages before returning to outbound requests.
        let mut idle = false;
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
                                    ReplyTag::CreateTarget { tab_id, .. }
                                    | ReplyTag::AttachTarget { tab_id, .. } => {
                                        let _ = ev_tx.send(EngineEvent::TabFailed {
                                            tab_id,
                                            error: msg.to_string(),
                                        });
                                    }
                                    ReplyTag::AttachFramebuffer { session_id } => {
                                        let _ = ev_tx.send(EngineEvent::FramebufferFailed {
                                            session_id,
                                            error: msg.to_string(),
                                        });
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
                                    } else {
                                        let _ = ev_tx.send(EngineEvent::TabFailed {
                                            tab_id,
                                            error: "the engine returned no target".into(),
                                        });
                                        woke_any = true;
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
                                        // A person drives Heme. Over CDP the engine reports
                                        // `navigator.webdriver`, and sites such as DuckDuckGo
                                        // then refuse to serve results.
                                        wire.send(
                                            Some(sid),
                                            "Emulation.setAutomationOverride",
                                            json!({ "enabled": false }),
                                            ReplyTag::Ignore,
                                        );
                                        // The engine's service workers can fail to answer a
                                        // fetch, which fails every request of the page they
                                        // control (Google News after a reload). Go to the network.
                                        wire.send(
                                            Some(sid),
                                            "Network.setBypassServiceWorker",
                                            json!({ "bypass": true }),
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
                                            attach_framebuffer_params(slot_bytes, slots),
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
                                    } else {
                                        let _ = ev_tx.send(EngineEvent::TabFailed {
                                            tab_id,
                                            error: "the engine returned no session".into(),
                                        });
                                        woke_any = true;
                                    }
                                }
                                ReplyTag::AttachFramebuffer { session_id } => {
                                    if let Some(path) = res.get("path").and_then(|v| v.as_str()) {
                                        let slot_bytes = res
                                            .get("slotBytes")
                                            .and_then(|v| v.as_u64())
                                            .unwrap_or(0)
                                            as usize;
                                        let slots =
                                            res.get("slots").and_then(|v| v.as_u64()).unwrap_or(2)
                                                as u32;
                                        let _ = ev_tx.send(EngineEvent::FramebufferAttached {
                                            session_id,
                                            path: path.to_string(),
                                            slot_bytes,
                                            slots,
                                        });
                                        woke_any = true;
                                    } else {
                                        let _ = ev_tx.send(EngineEvent::FramebufferFailed {
                                            session_id,
                                            error: "the engine returned no file".into(),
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
                                    let _ =
                                        ev_tx.send(EngineEvent::ConsoleLog { session_id, entry });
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
                ReadFrame::Closed => {
                    engine_exited(&ev_tx);
                    return;
                }
                ReadFrame::WouldBlock => {
                    idle = true;
                    break;
                }
                ReadFrame::Error(e) => {
                    let _ = ev_tx.send(EngineEvent::Error(format!("CDP connection closed: {e}")));
                    engine_exited(&ev_tx);
                    return;
                }
            }
        }
        if woke_any {
            repaint_ctx.request_repaint();
        }
        if idle {
            wire.transport.wait();
        }
    }
}

struct Wire {
    transport: CdpTransport,
    next_id: u64,
    pending: HashMap<u64, ReplyTag>,
    /// The engine stopped taking input.
    broken: bool,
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
        if !self.transport.send_text(&obj.to_string()) {
            self.broken = true;
        }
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
                required_bytes: p.get("requiredBytes").and_then(|v| v.as_u64()).unwrap_or(0)
                    as usize,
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
        "Blood.framebufferError" => {
            let _ = ev_tx.send(EngineEvent::FramebufferFailed {
                session_id,
                error: p
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("frame write failed")
                    .to_string(),
            });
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

    #[test]
    fn framer_splits_messages_across_reads() {
        let mut f = Framer::default();
        f.push(b"{\"a\":");
        assert_eq!(f.next(), None);
        f.push(b"1}\0{\"b\":2}\0{\"c\"");
        assert_eq!(f.next().as_deref(), Some("{\"a\":1}"));
        assert_eq!(f.next().as_deref(), Some("{\"b\":2}"));
        assert_eq!(f.next(), None);
        assert_eq!(f.pending(), 4);
        f.push(b":3}\0");
        assert_eq!(f.next().as_deref(), Some("{\"c\":3}"));
        assert_eq!(f.next(), None);
        assert_eq!(f.pending(), 0);
    }

    #[test]
    fn framer_keeps_a_long_tail_while_dropping_what_was_read() {
        let mut f = Framer::default();
        let big = vec![b'x'; 200_000];
        f.push(b"first\0");
        f.push(&big[..100_000]);
        assert_eq!(f.next().as_deref(), Some("first"));
        assert_eq!(f.next(), None);
        f.push(&big[100_000..]);
        assert_eq!(f.next(), None);
        f.push(b"\0");
        assert_eq!(f.next().map(|m| m.len()), Some(200_000));
        assert_eq!(f.pending(), 0);
    }

    fn engine() -> Option<BloodClient> {
        let bin = PathBuf::from("../../stage/bin/blood-browser");
        if !bin.exists() {
            eprintln!("skipped: no engine at {}", bin.display());
            return None;
        }
        Some(BloodClient::launch(bin, None, egui::Context::default()).expect("launch over pipe"))
    }

    /// The first event `pick` accepts, acknowledging frames on the way.
    fn wait_for<T>(client: &BloodClient, mut pick: impl FnMut(&EngineEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            for ev in client.drain_events() {
                if let EngineEvent::FrameReady(f) = &ev {
                    if !f.overflow {
                        client.ack_framebuffer(&f.session_id, f.seq);
                    }
                }
                if let Some(found) = pick(&ev) {
                    return found;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for an engine event");
    }

    fn open_tab(client: &BloodClient, html: &str) -> (String, String) {
        client.create_tab(
            1,
            format!("data:text/html,{html}"),
            512 * 1024,
            3,
            320,
            240,
            1.0,
            false,
        );
        // These arrive in no fixed order, so gather them in one pass.
        let (mut sid, mut path, mut navigated) = (None, None, false);
        wait_for(client, |ev| {
            match ev {
                EngineEvent::TabAttached { session_id, .. } => sid = Some(session_id.clone()),
                EngineEvent::FramebufferAttached { path: p, .. } => path = Some(p.clone()),
                EngineEvent::Navigated { url, .. } if url.starts_with("data:") => navigated = true,
                EngineEvent::LoadingChanged { loading: false, .. } if navigated => {
                    return sid.clone().zip(path.clone());
                }
                _ => {}
            }
            None
        })
    }

    #[test]
    fn dropping_the_client_lets_the_engine_remove_its_framebuffer() {
        let Some(client) = engine() else { return };
        let (_, path) = open_tab(&client, "<p>bye</p>");
        assert!(std::path::Path::new(&path).exists());
        let started = Instant::now();
        drop(client);
        assert!(
            !std::path::Path::new(&path).exists(),
            "framebuffer file left behind: {path}"
        );
        assert!(started.elapsed() < EXIT_GRACE, "engine had to be killed");
    }

    #[test]
    fn engine_exit_is_reported() {
        let Some(mut client) = engine() else { return };
        let (_, path) = open_tab(&client, "<p>gone</p>");
        client.child.kill().expect("kill engine");
        wait_for(&client, |ev| {
            matches!(ev, EngineEvent::EngineExited).then_some(())
        });
        // A killed engine leaves its framebuffer behind.
        let path = std::path::Path::new(&path);
        let _ = std::fs::remove_file(path);
        let _ = path.parent().map(std::fs::remove_dir);
    }

    #[test]
    fn cut_copies_the_selection_and_removes_it_from_the_field() {
        let Some(client) = engine() else { return };
        let (sid, _) = open_tab(
            &client,
            "<input id=i value='keep cut'><input id=p type=password value=secret>\
             <script>i.focus();i.setSelectionRange(5,8)</script>",
        );
        let clip = |ev: &EngineEvent| match ev {
            EngineEvent::ClipboardText { text } => Some(text.clone()),
            _ => None,
        };
        let result = |ev: &EngineEvent| match ev {
            EngineEvent::ConsoleLog { entry, .. } if entry.level == ConsoleLevel::Result => {
                Some(entry.text.clone())
            }
            _ => None,
        };
        client.copy_selection(&sid, false);
        assert_eq!(wait_for(&client, clip), "cut");
        client.copy_selection(&sid, true);
        assert_eq!(wait_for(&client, clip), "cut");
        client.eval_console(&sid, "i.value + '|' + i.selectionStart");
        assert_eq!(wait_for(&client, result), "keep |5");
        // Nothing leaves a password field.
        client.eval_console(&sid, "p.focus(); p.select(); 'ready'");
        assert_eq!(wait_for(&client, result), "ready");
        client.copy_selection(&sid, false);
        client.eval_console(&sid, "'after'");
        let mut leaked = None;
        wait_for(&client, |ev| {
            if let Some(text) = clip(ev) {
                leaked = Some(text);
            }
            result(ev).filter(|r| r == "after")
        });
        assert_eq!(leaked, None);
    }

    fn eval_result(client: &BloodClient, sid: &str, expr: &str) -> String {
        client.eval_console(sid, expr);
        wait_for(client, |ev| match ev {
            EngineEvent::ConsoleLog { entry, .. } if entry.level == ConsoleLevel::Result => {
                Some(entry.text.clone())
            }
            _ => None,
        })
    }

    #[test]
    fn a_typed_key_reaches_the_page_as_key_events_and_is_inserted_once() {
        let Some(client) = engine() else { return };
        let (sid, _) = open_tab(
            &client,
            "<input id=i><script>var seen='';             addEventListener('keydown',e=>seen+='d'+e.key);             addEventListener('keyup',e=>seen+='u'+e.key);i.focus()</script>",
        );
        for key in [("a", "KeyA", 65), (" ", "Space", 32)] {
            client.dispatch_key(&sid, "rawKeyDown", key.0, key.1, key.2, "", 0, false);
            client.insert_text(&sid, key.0);
            client.dispatch_key(&sid, "keyUp", key.0, key.1, key.2, "", 0, false);
        }
        assert_eq!(
            eval_result(&client, &sid, "i.value + '|' + seen"),
            "a |dauad u "
        );
    }

    #[test]
    fn a_message_larger_than_the_pipe_buffer_is_delivered() {
        let Some(client) = engine() else { return };
        let (sid, _) = open_tab(
            &client,
            "<textarea id=t></textarea><script>t.focus()</script>",
        );
        client.insert_text(&sid, &"x".repeat(2 * 1024 * 1024));
        assert_eq!(eval_result(&client, &sid, "t.value.length"), "2097152");
    }

    #[test]
    fn a_page_does_not_see_an_automated_browser() {
        let Some(client) = engine() else { return };
        let (sid, _) = open_tab(&client, "<p>hi</p>");
        assert_eq!(eval_result(&client, &sid, "navigator.webdriver"), "false");
    }

    #[test]
    fn a_refused_framebuffer_is_reported_for_its_page() {
        let Some(client) = engine() else { return };
        let (sid, _) = open_tab(&client, "<p>hi</p>");
        client.reattach_framebuffer(&sid, 1 << 40, 3);
        let failed = wait_for(&client, |ev| match ev {
            EngineEvent::FramebufferFailed { session_id, .. } => Some(session_id.clone()),
            _ => None,
        });
        assert_eq!(failed, sid);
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
