// node tests/cdp/framebuffer.mjs BIN
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { closeSync, existsSync, openSync, readSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { createServer as createNetServer } from 'node:net';
import { resolve } from 'node:path';

const bin = resolve(process.argv[2] ?? 'stage/bin/blood-browser');

async function pickPort() {
  const srv = createNetServer();
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  const { port } = srv.address();
  await new Promise((r) => srv.close(r));
  return port;
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.waiters = [];
    this.events = [];
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id) {
        const entry = this.pending.get(msg.id);
        if (entry) {
          this.pending.delete(msg.id);
          if (msg.error) entry.reject(new Error(`${msg.error.code}: ${msg.error.message}`));
          else entry.resolve(msg.result);
        }
        return;
      }
      for (let i = this.waiters.length - 1; i >= 0; i--) {
        if (this.waiters[i].pred(msg)) {
          const [w] = this.waiters.splice(i, 1);
          clearTimeout(w.timer);
          w.resolve(msg);
          return;
        }
      }
      this.events.push(msg);
    });
  }

  send(method, params = {}, sessionId = undefined) {
    const id = this.nextId++;
    const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP timeout on ${method}`));
      }, 10_000);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(timer);
          resolve(v);
        },
        reject: (e) => {
          clearTimeout(timer);
          reject(e);
        },
      });
      this.ws.send(JSON.stringify(payload));
    });
  }

  waitEvent(pred, timeoutMs = 10_000, label = 'CDP event') {
    const idx = this.events.findIndex(pred);
    if (idx >= 0) {
      const [ev] = this.events.splice(idx, 1);
      return Promise.resolve(ev);
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const i = this.waiters.indexOf(entry);
        if (i >= 0) this.waiters.splice(i, 1);
        reject(new Error(`Timed out waiting for ${label} (queued events: ${this.events.map((e) => e.method).join(', ')})`));
      }, timeoutMs);
      const entry = { pred, resolve, timer };
      this.waiters.push(entry);
    });
  }
}

const site = createServer((req, res) => {
  res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
  if (req.url === '/extra') {
    res.end(`<!doctype html>
      <base href="http://127.0.0.1:${site.address().port}/sub/">
      <style>
        body { margin: 0; background: #ffffff; font: 16px/24px monospace; }
        #base-link { position: absolute; left: 10px; top: 10px; display: block; width: 120px; height: 24px; }
        #vanish { position: absolute; left: 10px; top: 44px; display: block; width: 120px; height: 24px; }
        #frame-wrap { position: absolute; left: 40px; top: 90px; width: 220px; height: 80px; overflow: hidden; }
        #frame { width: 220px; height: 80px; border: 0; display: block; }
        #clip-wrap { position: absolute; left: 10px; top: 180px; width: 160px; height: 24px; overflow: hidden; }
        #clipped-inp { margin-top: 40px; width: 140px; height: 20px; }
      </style>
      <a id="base-link" href="target">Base link</a>
      <a id="vanish" href="gone" onmousemove="this.remove()">Vanish</a>
      <div id="frame-wrap"><iframe id="frame" srcdoc="<!doctype html><body style='margin:0'><input id='fi' value='abc' style='margin:0;width:160px;height:24px;font:16px monospace'></body>"></iframe></div>
      <div id="clip-wrap"><input id="clipped-inp" value="hidden"></div>`);
    return;
  }
  res.end(`<!doctype html>
    <style>
      body { margin: 0; background: #ffffff; font: 20px/30px monospace; }
      #swatch { position: absolute; left: 0; top: 0; width: 120px; height: 60px; background: rgb(220, 20, 40); }
      #link { position: absolute; left: 10px; top: 70px; display: block; width: 120px; height: 30px; }
      #para { position: absolute; left: 10px; top: 110px; margin: 0; }
      #inp { position: absolute; left: 10px; top: 150px; width: 160px; height: 28px; font: 16px monospace; }
    </style>
    <div id="swatch"></div>
    <a id="link" href="/next">Go next</a>
    <p id="para">Selectable text</p>
    <input id="inp" value="hello">`);
});
await new Promise((r) => site.listen(0, '127.0.0.1', r));
const pageUrl = `http://127.0.0.1:${site.address().port}/`;

const port = await pickPort();
const proc = spawn(
  bin,
  ['--remote-debugging-port', String(port), '--no-startup-window', '--process-per-page'],
  { stdio: ['ignore', 'ignore', 'pipe'] },
);

let stderr = '';
proc.stderr.on('data', (d) => {
  stderr += String(d);
});

let ws;
try {
  let wsUrl = '';
  for (let i = 0; i < 60; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok) {
        const j = await r.json();
        wsUrl = j.webSocketDebuggerUrl;
        break;
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 100));
  }
  assert.ok(wsUrl, `Failed to connect to blood-browser CDP. stderr:\n${stderr}`);

  ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve, { once: true });
    ws.addEventListener('error', reject, { once: true });
  });
  const cdp = new CdpClient(ws);

  const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
  await cdp.send('Page.enable', {}, sessionId);
  await cdp.send(
    'Emulation.setDeviceMetricsOverride',
    { width: 320, height: 240, deviceScaleFactor: 1, mobile: false },
    sessionId,
  );

  // 1. Caller-supplied path and out-of-range slotBytes must be rejected.
  await assert.rejects(
    cdp.send(
      'Blood.attachFramebuffer',
      { path: '/tmp/arbitrary.rgba', slotBytes: 4096, slots: 3 },
      sessionId,
    ),
  );
  await assert.rejects(
    cdp.send('Blood.attachFramebuffer', { slotBytes: 128, slots: 3 }, sessionId),
  );

  // 2. Deliberately small slotBytes triggers overflow with requiredBytes.
  const small = await cdp.send(
    'Blood.attachFramebuffer',
    { slotBytes: 4096, slots: 3, minIntervalMs: 8 },
    sessionId,
  );
  assert.equal(small.ok, true);
  assert.ok(small.path && existsSync(small.path));
  const smallPath = small.path;
  if (process.platform !== 'win32') {
    assert.equal(statSync(smallPath).mode & 0o777, 0o600);
  }

  await cdp.send('Page.navigate', { url: pageUrl }, sessionId);
  const ov = await cdp.waitEvent(
    (e) => e.sessionId === sessionId && e.method === 'Blood.framebufferReady' && e.params.overflow,
  );
  assert.equal(ov.params.overflow, true);
  assert.ok(ov.params.requiredBytes >= 320 * 240 * 4);
  // The overflow is said once for a size, not on every tick.
  await new Promise((r) => setTimeout(r, 500));
  assert.equal(
    cdp.events.filter(
      (e) => e.method === 'Blood.framebufferReady' && e.params.overflow && e.params.requiredBytes === ov.params.requiredBytes,
    ).length,
    0,
    'an unchanged overflow must not repeat',
  );

  // 3. Pipelined double re-attach: both succeed in order and earlier backing files are unlinked.
  const slotBytes = 512 * 1024;
  const [mid, attached] = await Promise.all([
    cdp.send(
      'Blood.attachFramebuffer',
      { slotBytes, slots: 3, minIntervalMs: 8, maxFramesInFlight: 1, maxWidth: 160 },
      sessionId,
    ),
    cdp.send(
      'Blood.attachFramebuffer',
      { slotBytes, slots: 3, minIntervalMs: 8, maxFramesInFlight: 1 },
      sessionId,
    ),
  ]);
  assert.equal(mid.ok, true);
  assert.equal(attached.ok, true);
  assert.equal(attached.slots, 3);
  assert.ok(attached.path && attached.path !== smallPath && attached.path !== mid.path);
  assert.equal(existsSync(smallPath), false, 'old backing file must be removed on re-attach');
  assert.equal(existsSync(mid.path), false, 'superseded pipelined backing file must be removed');
  // Discard any pre-detach frames emitted for `small` or `mid` before `attached` replaced them.
  cdp.events = cdp.events.filter(
    (e) =>
      !(
        e.sessionId === sessionId &&
        e.method === 'Blood.framebufferReady' &&
        (e.params.overflow || e.params.width !== 320)
      ),
  );
  const fd = openSync(attached.path, 'r');

  const frameEv = await cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.framebufferReady' &&
      !e.params.overflow &&
      e.params.width === 320 &&
      e.params.height === 240,
    10_000,
    'initial 320x240 frame',
  );
  const { offset, width, seq } = frameEv.params;
  const sample = Buffer.alloc(4);
  readSync(fd, sample, 0, 4, offset + (10 * width + 10) * 4);
  assert.equal(sample[0], 220, `expected crimson red pixel, got ${[...sample]}`);
  assert.equal(sample[1], 20);
  assert.equal(sample[2], 40);
  assert.equal(sample[3], 255);

  // 4. Invalid acks ({}, { seq: 0 }, { seq: -1 }, stale/future) must NOT release backpressure.
  await cdp.send(
    'Runtime.evaluate',
    { expression: "document.getElementById('swatch').style.background = 'rgb(20, 180, 40)'" },
    sessionId,
  );
  await cdp.send('Blood.framebufferAck', {}, sessionId);
  await cdp.send('Blood.framebufferAck', { seq: 0 }, sessionId);
  await cdp.send('Blood.framebufferAck', { seq: -1 }, sessionId);
  await cdp.send('Blood.framebufferAck', { seq: seq + 999 }, sessionId);
  await assert.rejects(
    cdp.waitEvent(
      (e) =>
        e.sessionId === sessionId &&
        e.method === 'Blood.framebufferReady' &&
        !e.params.overflow &&
        e.params.width === 320,
      250,
      'unexpected frame after invalid ack',
    ),
    'invalid ack must not advance maxFramesInFlight=1 backpressure',
  );
  // Valid ack releases the pending frame; duplicate ack is harmless.
  const nextFramePromise = cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.framebufferReady' &&
      !e.params.overflow &&
      e.params.seq > seq,
  );
  await cdp.send('Blood.framebufferAck', { seq }, sessionId);
  await cdp.send('Blood.framebufferAck', { seq }, sessionId);
  const frame2 = await nextFramePromise;
  await cdp.send('Blood.framebufferAck', { seq: frame2.params.seq }, sessionId);

  // 5. Blood.pointerState over link and paragraph text.
  const linkPtrPromise = cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.pointerState' &&
      e.params.cursor === 'pointer',
  );
  await cdp.send(
    'Input.dispatchMouseEvent',
    { type: 'mouseMoved', x: 25, y: 80, button: 'none', buttons: 0 },
    sessionId,
  );
  const linkPtr = await linkPtrPromise;
  assert.equal(linkPtr.params.hoverUrl, `${pageUrl}next`);

  const textPtrPromise = cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.pointerState' &&
      e.params.cursor === 'text',
  );
  await cdp.send(
    'Input.dispatchMouseEvent',
    { type: 'mouseMoved', x: 25, y: 120, button: 'none', buttons: 0 },
    sessionId,
  );
  const textPtr = await textPtrPromise;
  assert.equal(textPtr.params.hoverUrl, '');

  // Helper for steps 6-7: ack every incoming frame like a real client so maxFramesInFlight=1 never stalls.
  async function waitFrame(pred, label) {
    while (true) {
      const ev = await cdp.waitEvent(
        (e) =>
          e.sessionId === sessionId &&
          e.method === 'Blood.framebufferReady' &&
          !e.params.overflow,
        10_000,
        label,
      );
      await cdp.send('Blood.framebufferAck', { seq: ev.params.seq }, sessionId);
      if (pred(ev)) return ev;
    }
  }

  // 6. Focus <input>, then move caret via scripted setSelectionRange (pixel-identical frame).
  await cdp.send(
    'Input.dispatchMouseEvent',
    { type: 'mousePressed', x: 80, y: 162, button: 'left', buttons: 1, clickCount: 1 },
    sessionId,
  );
  await cdp.send(
    'Input.dispatchMouseEvent',
    { type: 'mouseReleased', x: 80, y: 162, button: 'left', buttons: 0, clickCount: 1 },
    sessionId,
  );
  const caretEv = await waitFrame((e) => e.params.caret !== null, 'initial input caret');
  assert.ok(caretEv.params.caret.h > 0);

  await cdp.send(
    'Runtime.evaluate',
    { expression: "var i=document.getElementById('inp'); i.focus(); i.setSelectionRange(0, 0)" },
    sessionId,
  );
  const c0 = await waitFrame(
    (e) => e.params.caret !== null && e.params.caret.x < caretEv.params.caret.x - 10,
    'caret move to 0',
  );
  await cdp.send(
    'Runtime.evaluate',
    { expression: "document.getElementById('inp').setSelectionRange(5, 5)" },
    sessionId,
  );
  await waitFrame(
    (e) => e.params.caret !== null && e.params.caret.x > c0.params.caret.x + 10,
    'caret move to 5',
  );

  // 7. <base href>, stationary pointer DOM update, self-removing link, and focused <iframe> input.
  const loadExtra = cdp.waitEvent(
    (e) => e.sessionId === sessionId && e.method === 'Page.loadEventFired',
    10_000,
    'Page.loadEventFired (/extra)',
  );
  await cdp.send('Page.navigate', { url: `${pageUrl}extra` }, sessionId);
  await loadExtra;
  await waitFrame(() => true, 'extra page frame');

  const baseLinkPromise = cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.pointerState' &&
      e.params.hoverUrl === `${pageUrl}sub/target`,
    10_000,
    'baseLink pointerState',
  );
  await cdp.send(
    'Input.dispatchMouseEvent',
    { type: 'mouseMoved', x: 25, y: 20, button: 'none', buttons: 0 },
    sessionId,
  );
  await baseLinkPromise;

  // Mutating cursor and href under a stationary pointer emits an updated Blood.pointerState.
  const stationaryPtrPromise = cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.pointerState' &&
      e.params.hoverUrl === `${pageUrl}sub/updated` &&
      e.params.cursor === 'crosshair',
    10_000,
    'stationary pointerState update',
  );
  await cdp.send(
    'Runtime.evaluate',
    {
      expression:
        "var a=document.getElementById('base-link'); a.setAttribute('href','updated'); a.style.cursor='crosshair';",
    },
    sessionId,
  );
  await stationaryPtrPromise;
  await waitFrame(() => true, 'post-mutation frame');

  // Moving onto #vanish triggers onmousemove="this.remove()"; post-handler re-hit clears hoverUrl.
  const vanishPromise = cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.pointerState' &&
      e.params.hoverUrl === '' &&
      e.params.cursor === 'default',
    10_000,
    'vanish pointerState',
  );
  await cdp.send(
    'Input.dispatchMouseEvent',
    { type: 'mouseMoved', x: 25, y: 54, button: 'none', buttons: 0 },
    sessionId,
  );
  await vanishPromise;

  // Focus input inside the iframe positioned at (40, 90) and verify top-viewport caret coordinates.
  await cdp.send(
    'Runtime.evaluate',
    {
      expression:
        "var fi=document.getElementById('frame').contentDocument.getElementById('fi'); fi.focus(); fi.setSelectionRange(3, 3);",
    },
    sessionId,
  );
  const iframeCaret = await waitFrame(
    (e) => e.params.caret !== null && e.params.caret.x >= 40 && e.params.caret.y >= 90,
    'iframe caret',
  );
  assert.ok(iframeCaret.params.caret.h > 0);

  // Clipping the iframe's parent overflow:hidden container clears the reported caret.
  await cdp.send(
    'Runtime.evaluate',
    { expression: "document.getElementById('frame-wrap').style.height = '0px';" },
    sessionId,
  );
  await waitFrame((e) => e.params.caret === null, 'clipped iframe clears caret');

  // Restore iframe caret, then focus an input hidden below an overflow:hidden parent.
  await cdp.send(
    'Runtime.evaluate',
    { expression: "document.getElementById('frame-wrap').style.height = '80px';" },
    sessionId,
  );
  await waitFrame(
    (e) => e.params.caret !== null && e.params.caret.x >= 40 && e.params.caret.y >= 90,
    'restored iframe caret',
  );
  await cdp.send(
    'Runtime.evaluate',
    {
      expression:
        "var ci=document.getElementById('clipped-inp'); ci.focus({preventScroll:true}); ci.setSelectionRange(0, 0);",
    },
    sessionId,
  );
  const clippedCaret = await waitFrame(
    (e) => e.params.caret === null,
    'clipped input clears caret',
  );

  // 8. Small maxWidth cap (dpr <= 0.01) honors cap AND monotonic seq prevents stale ack reuse.
  const prevSeq = clippedCaret.params.seq;
  closeSync(fd);
  const capped = await cdp.send(
    'Blood.attachFramebuffer',
    { slotBytes: 4096, slots: 2, minIntervalMs: 8, maxFramesInFlight: 1, maxWidth: 1 },
    sessionId,
  );
  assert.equal(capped.ok, true);
  assert.equal(existsSync(attached.path), false, 'previous backing file removed on re-attach');
  const cappedFrame = await cdp.waitEvent(
    (e) =>
      e.sessionId === sessionId &&
      e.method === 'Blood.framebufferReady' &&
      !e.params.overflow &&
      e.params.width === 1,
    10_000,
    'maxWidth=1 capped frame',
  );
  assert.equal(cappedFrame.params.overflow, false);
  assert.equal(cappedFrame.params.width, 1);
  assert.ok(cappedFrame.params.seq > prevSeq, 'seq must increase monotonically across re-attach');
  // A late ack from the prior attachment must not release the new attachment's frame.
  await cdp.send(
    'Runtime.evaluate',
    { expression: "document.body.style.background = '#eeeeee'" },
    sessionId,
  );
  await cdp.send('Blood.framebufferAck', { seq: prevSeq }, sessionId);
  await assert.rejects(
    cdp.waitEvent(
      (e) =>
        e.sessionId === sessionId &&
        e.method === 'Blood.framebufferReady' &&
        !e.params.overflow &&
        e.params.seq > cappedFrame.params.seq,
      250,
      'stale prior-attachment ack must not release new frame',
    ),
  );
  await cdp.send('Blood.framebufferAck', { seq: cappedFrame.params.seq }, sessionId);
  // Wait for the background change triggered above, ack it, then verify idle polls don't re-emit.
  const bgFrame = await waitFrame(
    (e) => e.params.seq > cappedFrame.params.seq && e.params.width === 1,
    'background change frame',
  );
  await assert.rejects(
    cdp.waitEvent(
      (e) =>
        e.sessionId === sessionId &&
        e.method === 'Blood.framebufferReady' &&
        !e.params.overflow &&
        e.params.seq > bgFrame.params.seq,
      400,
      'idle poll must not duplicate unchanged frame',
    ),
  );

  // A running animation that changes no pixel must not re-emit either.
  await cdp.send(
    'Runtime.evaluate',
    {
      expression: `(() => {
        const s = document.createElement('style');
        s.textContent = '@keyframes spin { to { transform: rotate(360deg) } } #spin { position: absolute; left: -500px; top: -500px; width: 10px; height: 10px; animation: spin 1s linear infinite }';
        document.head.append(s);
        const d = document.createElement('div');
        d.id = 'spin';
        document.body.append(d);
      })()`,
    },
    sessionId,
  );
  await assert.rejects(
    cdp.waitEvent(
      (e) =>
        e.sessionId === sessionId &&
        e.method === 'Blood.framebufferReady' &&
        !e.params.overflow &&
        e.params.seq > bgFrame.params.seq,
      500,
      'an off-screen animation must not duplicate unchanged frames',
    ),
  );

  // 9. Clean detach unlinks the front-managed backing file.
  await cdp.send('Blood.detachFramebuffer', {}, sessionId);
  assert.equal(existsSync(capped.path), false, 'detach must remove front-managed shm file');
  await cdp.send('Target.closeTarget', { targetId });
  console.log('ok: framebuffer CDP integration test passed');
} finally {
  if (ws) ws.close();
  proc.kill('SIGTERM');
  site.close();
}
