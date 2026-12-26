import assert from 'node:assert/strict';
import { test } from 'node:test';
import { bootViewer } from './page.mjs';

class FakeVideoDecoder {
  static async isConfigSupported() { return { supported: true }; }
  constructor() { this.state = 'unconfigured'; }
  configure() { this.state = 'configured'; }
  decode() {}
  close() { this.state = 'closed'; }
}

// One message of the page's video stream: type, 4-byte big-endian length, body
function message(kind, json) {
  const body = new TextEncoder().encode(JSON.stringify(json));
  const m = new Uint8Array(5 + body.length);
  m[0] = kind;
  new DataView(m.buffer).setUint32(1, body.length);
  m.set(body, 5);
  return m;
}

// `/video` answers with `chunks`, then stays open; everything else never answers
function videoFetch(chunks) {
  return url => {
    if (!String(url).startsWith('/video?')) return new Promise(() => {});
    const queue = [...chunks];
    return Promise.resolve({
      ok: true, status: 200,
      body: { getReader: () => ({ read: () => queue.length ? Promise.resolve({ value: queue.shift(), done: false }) : new Promise(() => {}) }) },
    });
  };
}

function livePhone(chunks) {
  const page = bootViewer({ VideoDecoder: FakeVideoDecoder, fetch: videoFetch(chunks) });
  page.S.mode = 'live';
  page.S.udid = 'PHONE-DARK';
  page.S.deviceVideo = true;
  page.S.size = { w: 390, h: 844 };
  page.S.display = { id: 'd1', width: 390, height: 844, rotation: 0 };
  return page;
}

const settle = () => new Promise(r => setTimeout(r, 0));

// A locked phone's display goes dark and the phone sends no video: the daemon says `screen: off`. The page says so with
// a button to wake it, instead of giving the phone's video up after 9 s and ending at "Picture lost"
test('a dark screen is said with a wake button, and the page stops waiting for a first frame', async () => {
  const page = livePhone([message(3, { rotation: 0 }), message(3, { screen: 'off' })]);
  page.connect();
  const firstFrame = page.timers.findLast(t => t.kind === 'timeout' && t.ms === 9000);
  assert.ok(firstFrame, 'the first-frame timer runs while connecting');
  await settle(); await settle();

  assert.equal(page.V.screenOff, true);
  assert.equal(firstFrame.cleared, true, 'no giving up on a phone that only sleeps');
  const note = page.el('stage-msg');
  assert.equal(note.hidden, false);
  assert.match(note.innerHTML, /手机屏幕熄了/);
  assert.match(note.innerHTML, /data-action="wake-screen"/);
  page.renderFeed();
  assert.match(page.el('feed-text').textContent, /屏幕熄了/);

  // waking is connecting again: the daemon gives a page that comes to a quiet stream a new one, which lights the screen
  page.fetchCalls.length = 0;
  page.wakeScreen();
  assert.equal(page.fetchCalls.filter(c => c.url.startsWith('/video?')).length, 1, 'connected again');
  assert.equal(page.V.screenOff, false, 'a new connection starts out not knowing the screen is off');
  assert.equal('screenOff' in page.el('stage-msg').dataset, false, 'the note went');
  assert.equal(page.el('stage-msg').textContent, '正在连接画面…');
});

// The video is back (the phone lit up by itself, or someone unlocked it): the note goes and the picture is waited for
test('the screen coming back takes the note away and waits for the picture again', async () => {
  const page = livePhone([message(3, { screen: 'off' }), message(3, { screen: 'on' })]);
  page.connect();
  await settle(); await settle();

  assert.equal(page.V.screenOff, false);
  assert.equal('screenOff' in page.el('stage-msg').dataset, false, 'the note went');
  assert.equal(page.el('stage-msg').textContent, '正在连接画面…');
  const rearmed = page.timers.findLast(t => t.kind === 'timeout' && t.ms === 9000);
  assert.equal(rearmed.cleared, false, 'no frame yet: waiting for the first one again');
});

test('the dark-screen note is in English too', () => {
  const page = bootViewer({ lang: 'en', fetch: () => new Promise(() => {}) });
  assert.equal(page.tr('手机屏幕熄了（手机锁着），这时它不发画面。'), 'The phone’s screen is off (it’s locked), so it sends no picture.');
  assert.equal(page.tr('唤醒屏幕'), 'Wake the screen');
  assert.equal(page.tr('屏幕熄了 · 手机锁着'), 'Screen off · phone locked');
});
