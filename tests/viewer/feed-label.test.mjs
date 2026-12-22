import assert from 'node:assert/strict';
import { test } from 'node:test';
import { bootViewer } from './page.mjs';

function liveFeed() {
  const page = bootViewer({ fetch: () => new Promise(() => {}) });
  page.S.mode = 'live';
  page.S.stream = 'ok';
  page.S.udid = 'PHONE-FEED';
  page.S.size = { w: 390, h: 844 };
  page.S.display = { id: 'd1', width: 390, height: 844, rotation: 0 };
  page.el('live').naturalWidth = 390;
  page.el('live').naturalHeight = 844;
  return page;
}

test('feed_label_names_the_agent_on_android', () => {
  const page = liveFeed();
  page.applyInfo({ udid: 'PHONE-FEED', state: 'Ready', platform: 'android', display: page.S.display, width: 390, height: 844 });
  assert.equal(page.S.platform, 'android');
  page.S.stream = 'ok';
  page.renderFeed();
  const label = page.el('feed-text').textContent;
  assert.match(label, /UiAutomator2/);
  assert.doesNotMatch(label, /WDA/);
});

test('feed label on iOS still names WDA, and a daemon that says nothing is iOS', () => {
  const page = liveFeed();
  assert.equal(page.S.platform, 'ios');
  page.renderFeed();
  assert.match(page.el('feed-text').textContent, /实时画面 · WDA · MJPEG/);

  page.applyInfo({ udid: 'PHONE-FEED', state: 'Ready', platform: 'ios', display: page.S.display, width: 390, height: 844 });
  assert.equal(page.S.platform, 'ios');
  page.S.stream = 'ok';
  page.renderFeed();
  assert.match(page.el('feed-text').textContent, /WDA/);
  assert.doesNotMatch(page.el('feed-text').textContent, /UiAutomator2/);

  page.applyInfo({ udid: 'PHONE-FEED', state: 'Ready', display: page.S.display, width: 390, height: 844 });
  assert.equal(page.S.platform, 'ios', 'an older server without the key is iOS');
  page.S.dstatus = { route: 'native' };
  page.S.stream = 'ok';
  page.renderFeed();
  assert.match(page.el('feed-text').textContent, /原生/);
});
