import assert from 'node:assert/strict';
import { test } from 'node:test';
import { bootViewer } from './page.mjs';

// The page maps a click on the picture to a point of the phone's screen. Android publishes the display size in the
// orientation it is in now (2424x1080 px at 420 dpi, r90: 923x411 dp), iOS publishes the portrait size and a rotation to turn it by.
function livePage(platform, display, frame) {
  const page = bootViewer({ fetch: () => new Promise(() => {}) });
  page.S.mode = 'live';
  page.S.udid = 'PHONE-LAND';
  page.S.size = { w: display.width, h: display.height };
  page.applyInfo({ udid: 'PHONE-LAND', state: 'Ready', platform, display, width: display.width, height: display.height });
  page.S.display = display;
  page.S.stream = 'ok';
  const live = page.el('live');
  live.naturalWidth = frame.w;
  live.naturalHeight = frame.h;
  return page;
}

test('an Android phone in landscape can be tapped: its display is already the size it shows', () => {
  const display = { id: '2424x1080@420r90', width: 2424 / 2.625, height: 1080 / 2.625, rotation: 90 };
  const page = livePage('android', display, { w: 1212, h: 540 });
  const d = page.dims();
  assert.ok(d, 'a landscape frame of a landscape display is known');
  assert.equal(Math.round(d.W), 923);
  assert.equal(Math.round(d.H), 411);
  assert.equal(page.wdaTurn(1212, 540), 0);
  assert.equal(page.wdaTurn(540, 1212), 0, 'an Android frame is never turned by the page');
  // the stage is 390x844 and the picture is letterboxed in it: its centre is the screen's centre
  const p = page.toPoints(195, 422);
  assert.ok(p, 'a tap on the picture is not refused');
  assert.ok(Math.abs(p.x - 461.7) < 1 && Math.abs(p.y - 206) < 1, JSON.stringify(p));
  page.renderFeed();
  assert.doesNotMatch(page.el('feed-text').textContent, /仅可观看/);
});

test('an Android phone in portrait is unchanged, upside down too', () => {
  const portrait = { id: '1080x2424@420r0', width: 1080 / 2.625, height: 2424 / 2.625, rotation: 0 };
  const page = livePage('android', portrait, { w: 540, h: 1212 });
  assert.deepEqual([page.dims().W, page.dims().H], [portrait.width, portrait.height]);
  const upside = { ...portrait, id: '1080x2424@420r180', rotation: 180 };
  const flipped = livePage('android', upside, { w: 540, h: 1212 });
  assert.deepEqual([flipped.dims().W, flipped.dims().H], [upside.width, upside.height]);
});

test('an iPhone in landscape still publishes the portrait size and the page turns it', () => {
  const display = { id: 'ios-land', width: 390, height: 844, rotation: 90 };
  const page = livePage('ios', display, { w: 844, h: 390 });
  assert.deepEqual({ ...page.dims() }, { W: 844, H: 390 });
  assert.equal(page.wdaTurn(844, 390), 0, 'an upright landscape frame (EXIF) is not turned again');
  assert.equal(page.wdaTurn(390, 844), 90, 'a portrait frame of a landscape iPhone is turned');
  const p = page.toPoints(195, 422);
  assert.ok(Math.abs(p.x - 422) < 1 && Math.abs(p.y - 195) < 1, JSON.stringify(p));
});
