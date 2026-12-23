// The control page of an Android phone says nothing of WDA, signing or an Apple device (#8); an iPhone's page is
// unchanged.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { bootViewer } from './page.mjs';

const IOS_WORDS = /WDA|WebDriverAgent|签名|Apple|iPhone|iPad|sign/;

function phone(platform, lang = 'zh') {
  const page = bootViewer({ fetch: () => new Promise(() => {}), lang });
  page.S.mode = 'live';
  page.S.udid = 'PHONE-1';
  const display = platform === 'android'
    ? { id: '1080x2424@420r0', width: 411.42857142857144, height: 923.4285714285714, rotation: 0 }
    : { id: 'd1', width: 393, height: 852, rotation: 0 };
  page.applyInfo({ udid: 'PHONE-1', state: 'Ready', platform, display, width: display.width, height: display.height });
  // a picture in the display's shape, so the panel knows the screen's size
  page.S.stream = 'ok';
  page.el('live').naturalWidth = platform === 'android' ? 540 : 393 * 3;
  page.el('live').naturalHeight = platform === 'android' ? 1212 : 852 * 3;
  return page;
}

function panel(page, daemon, status) {
  page.S.daemon = { device: { udid: 'PHONE-1', name: 'Pixel' }, ...daemon };
  page.S.dstatus = status;
  page.S.devices = [];
  page.renderStatusPanel();
  return { facts: page.el('nav-facts').innerHTML, checks: page.el('nav-checks').innerHTML };
}

test('an Android phone\'s status panel names its agent and its size in whole dp', () => {
  const page = phone('android');
  const { facts, checks } = panel(page, { state: 'Ready', auto_unlock: false }, { route: 'wda', locked: false, foreground: 'Clock' });
  assert.match(facts, /UiAutomator2/);
  assert.match(facts, /411 × 923 dp/);
  assert.match(checks, /UiAutomator2/);
  assert.doesNotMatch(facts + checks, IOS_WORDS);
});

test('an Android phone that is starting its agent, or not allowed yet, gets Android steps and no sign button', () => {
  const page = phone('android');
  for (const state of ['WdaStarting', 'NeedsTrust', 'Absent']) {
    const { checks } = panel(page, { state, signed_in: true, last_error: state === 'WdaStarting' ? 'boom' : null }, null);
    assert.doesNotMatch(checks, IOS_WORDS, state);
    assert.doesNotMatch(checks, /data-action="sign"/, state);
  }
  assert.match(panel(page, { state: 'WdaStarting' }, null).checks, /UiAutomator2/);
  assert.match(panel(page, { state: 'NeedsTrust' }, null).checks, /USB 调试/);
});

test('an Android phone\'s picture notes say what to do on Android', () => {
  const page = phone('android');
  page.S.daemon = { state: 'Absent' };
  assert.match(page.stageNote(), /Android/);
  assert.doesNotMatch(page.stageNote(), IOS_WORDS);
  page.S.daemon = { state: 'NeedsTrust', device: { name: 'Pixel' } };
  assert.match(page.stageNote(), /USB 调试/);
  assert.doesNotMatch(page.stageNote(), /setup --reconfigure|IOS/);
  page.S.daemon = { state: 'NeedsTrust', device: { name: 'Pixel' }, state_text: 'Pixel: allow USB debugging on the device' };
  assert.match(page.stageNote(), /Pixel: allow USB debugging on the device/);
  page.S.daemon = { state: 'WdaStarting', device: { name: 'Pixel' }, signed_in: true };
  assert.match(page.stageNote(), /UiAutomator2/);
  page.S.daemon = { state: 'WdaStarting', device: { name: 'Pixel' }, signed_in: true, last_error: 'boom' };
  assert.match(page.stageNote(), /boom/);
  assert.doesNotMatch(page.stageNote(), IOS_WORDS);
  assert.doesNotMatch(page.stageNote(), /data-action="sign"/);
});

test('an Android phone\'s heading says Android, in both languages', () => {
  assert.equal(phone('android').el('intro-title').textContent, '让 AI 操作你的 Android 设备');
  assert.equal(phone('android', 'en').el('intro-title').textContent, 'Let AI operate your Android device');
  const en = phone('android', 'en');
  const { facts, checks } = panel(en, { state: 'WdaStarting' }, { route: 'wda' });
  assert.doesNotMatch(facts + checks, /[\u4e00-\u9fff]/, 'every new string has its English');
  en.S.daemon = { state: 'Absent' };
  assert.doesNotMatch(en.stageNote(), /[\u4e00-\u9fff]/);
});

test('an iPhone\'s page is unchanged: WDA checks, route, size in pt, Apple heading, sign button', () => {
  const page = phone('ios');
  assert.notEqual(page.el('intro-title').textContent, '让 AI 操作你的 Android 设备');
  let { facts, checks } = panel(page, { state: 'Ready' }, { route: 'wda' });
  assert.match(facts, /<dd class="fact-v">WDA<\/dd>/);
  assert.match(facts, /393 × 852 pt/);
  assert.match(checks, /WDA 运行中/);
  ({ checks } = panel(page, { state: 'NeedsSigning', signed_in: true }, null));
  assert.match(checks, /data-action="sign"/);
  page.S.daemon = { state: 'Absent' };
  assert.match(page.stageNote(), /用数据线连接 iPhone 或 iPad。/);
  page.S.daemon = { state: 'WdaStarting', device: { name: 'iPhone' }, signed_in: true, last_error: 'boom' };
  assert.match(page.stageNote(), /WebDriverAgent 启动失败/);
  assert.match(page.stageNote(), /data-action="sign"/);
});
