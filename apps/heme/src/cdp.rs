use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};
use tungstenite::Message;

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
    TargetInfo {
        target_id: String,
        url: String,
        title: String,
    },
    Navigated {
        session_id: String,
        url: String,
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
        shm_path: String,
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
        shm_path: String,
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
        shm_path: String,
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
        shm_path: String,
        slot_bytes: usize,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
        dark: bool,
    },
    HistoryStep {
        session_id: String,
        delta: i32,
    },
    CopySelection,
}

pub struct BloodClient {
    child: Child,
    tx: Sender<CdpReq>,
    rx: Receiver<EngineEvent>,
}

impl BloodClient {
    pub fn launch(
        binary: PathBuf,
        user_data_dir: Option<PathBuf>,
        repaint_ctx: egui::Context,
    ) -> Result<Self, String> {
        let port = pick_free_port()?;
        let mut cmd = Command::new(&binary);
        cmd.arg("--remote-debugging-port")
            .arg(port.to_string())
            .arg("--no-startup-window")
            .arg("--process-per-page");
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

        let (tx, req_rx) = mpsc::channel::<CdpReq>();
        let (ev_tx, rx) = mpsc::channel::<EngineEvent>();

        thread::Builder::new()
            .name("heme-cdp".into())
            .spawn(move || cdp_loop(ws_url, req_rx, ev_tx, repaint_ctx))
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
        shm_path: String,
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
            shm_path,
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
        shm_path: String,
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
            shm_path,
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
        self.send_session(session_id, "Page.navigate", json!({ "url": url }));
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

    pub fn reattach_framebuffer(
        &self,
        session_id: &str,
        path: &str,
        slot_bytes: usize,
        slots: u32,
    ) {
        self.send_session(
            session_id,
            "Blood.attachFramebuffer",
            json!({
                "path": path,
                "slotBytes": slot_bytes,
                "slots": slots,
                "minIntervalMs": 8,
            }),
        );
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

fn cdp_loop(
    ws_url: String,
    req_rx: Receiver<CdpReq>,
    ev_tx: Sender<EngineEvent>,
    repaint_ctx: egui::Context,
) {
    let (ws, _) = match tungstenite::connect(&ws_url) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = ev_tx.send(EngineEvent::Error(format!("WebSocket connect failed: {e}")));
            repaint_ctx.request_repaint();
            return;
        }
    };

    if let tungstenite::stream::MaybeTlsStream::Plain(ref stream) = ws.get_ref() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
    }

    let mut wire = Wire {
        ws,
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
                    let _ = wire.ws.close(None);
                    return;
                }
                CdpReq::CreateTab {
                    tab_id,
                    url,
                    shm_path,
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
                            shm_path,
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
                    shm_path,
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
                            shm_path,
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
            match wire.ws.read() {
                Ok(Message::Text(text)) => {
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
                                let _ = ev_tx.send(EngineEvent::Error(msg.to_string()));
                                woke_any = true;
                                continue;
                            }
                            let res = val.get("result").cloned().unwrap_or(Value::Null);
                            match tag {
                                ReplyTag::Ignore => {}
                                ReplyTag::CreateTarget {
                                    tab_id,
                                    url,
                                    shm_path,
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
                                                shm_path,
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
                                    shm_path,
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
                                                "path": shm_path,
                                                "slotBytes": slot_bytes,
                                                "slots": slots,
                                                "minIntervalMs": 8,
                                            }),
                                            ReplyTag::Ignore,
                                        );
                                        if let Some(u) = url {
                                            if !u.is_empty() && u != "about:blank" {
                                                wire.send(
                                                    Some(sid),
                                                    "Page.navigate",
                                                    json!({ "url": u }),
                                                    ReplyTag::Ignore,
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
                Ok(Message::Close(_)) => return,
                Ok(_) => {}
                Err(tungstenite::Error::Io(ref e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(e) => {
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
    ws: tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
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
        let _ = self.ws.send(Message::Text(obj.to_string().into()));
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

fn pick_free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

#[derive(Deserialize)]
struct VersionResp {
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: String,
}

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
