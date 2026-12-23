// The control page of an Android phone says nothing of WDA, signing or an Apple device (#8); an iPhone's page is
// unchanged.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { bootViewer } from './page.mjs';

const IOS_WORDS = /WDA|WebDriverAgent|签名|Apple|iPhone|iPad|sign|iphone-control setup|信任|Trust/;
// what /api/daemon sends as state_text for NeedsTrust whatever the platform (DeviceState::describe): iOS words
const TRUST_TEXT = '未配对：运行 iphone-control setup，在手机上点「信任」';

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
  page.S.daemon = { device: { udid: 'PHONE-1', name: 'Pixel', model: 'sdk_gphone64_arm64' }, ...daemon };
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
    const state_text = state === 'NeedsTrust' ? TRUST_TEXT : '';
    const { checks } = panel(page, { state, state_text, signed_in: true, last_error: state === 'WdaStarting' ? 'boom' : null }, null);
    assert.doesNotMatch(checks, IOS_WORDS, state);
    assert.doesNotMatch(checks, /data-action="sign"/, state);
  }
  assert.match(panel(page, { state: 'WdaStarting' }, null).checks, /UiAutomator2/);
  assert.match(panel(page, { state: 'NeedsTrust', state_text: TRUST_TEXT }, null).checks, /USB 调试/);
  // adb not allowed to use the device (udev): the daemon's reason, not “tap Allow”
  const why = panel(page, { state: 'NeedsTrust', state_text: TRUST_TEXT, state_reason: 'adb 没有权限使用 0A1B2C3D4E5F：<udev>' }, null).checks;
  assert.match(why, /adb 没有权限使用 0A1B2C3D4E5F：&lt;udev&gt;/);
  assert.doesNotMatch(why, /<udev>/);
  assert.doesNotMatch(why, IOS_WORDS);
});

test('an Android phone\'s picture notes say what to do on Android', () => {
  const page = phone('android');
  page.S.daemon = { state: 'Absent' };
  assert.match(page.stageNote(), /Android/);
  assert.doesNotMatch(page.stageNote(), IOS_WORDS);
  page.S.daemon = { state: 'NeedsTrust', device: { name: 'Pixel' }, state_text: TRUST_TEXT };
  assert.match(page.stageNote(), /Pixel 还没允许 USB 调试/);
  assert.doesNotMatch(page.stageNote(), IOS_WORDS);
  page.S.daemon = { state: 'NeedsTrust', device: { name: 'Pixel' }, state_text: TRUST_TEXT, state_reason: '0A1B2C3D4E5F 还没允许 USB 调试：在设备上点「允许」' };
  assert.equal(page.stageNote(), '0A1B2C3D4E5F 还没允许 USB 调试：在设备上点「允许」');
  page.S.daemon = { state: 'WdaStarting', device: { name: 'Pixel' }, signed_in: true };
  assert.match(page.stageNote(), /UiAutomator2/);
  page.S.daemon = { state: 'WdaStarting', device: { name: 'Pixel' }, signed_in: true, last_error: 'boom' };
  assert.match(page.stageNote(), /boom/);
  assert.doesNotMatch(page.stageNote(), IOS_WORDS);
  assert.doesNotMatch(page.stageNote(), /data-action="sign"/);
});

test('an Android phone with no agent running shows no route; its ids are not called ProductType and UDID', () => {
  const page = phone('android');
  const { facts } = panel(page, { state: 'WdaStarting' }, { route: 'none' });
  assert.doesNotMatch(facts, /操作通道/);
  const ids = page.el('nav-ids').innerHTML;
  assert.match(ids, /型号/);
  assert.match(ids, /设备 ID/);
  assert.doesNotMatch(ids, /ProductType|UDID/);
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

test('switching from an Android phone to an iPhone brings the Apple heading back', () => {
  const page = phone('android');
  page.applyInfo({ udid: 'PHONE-2', state: 'Ready', platform: 'ios', display: { id: 'd2', width: 393, height: 852, rotation: 0 }, width: 393, height: 852 });
  assert.equal(page.el('intro-title').textContent, '让 AI 操作你的 Apple 设备');
});

test('an iPhone\'s page is unchanged: WDA checks, route, size in pt, ids, heading, sign button', () => {
  const page = phone('ios');
  assert.equal(page.el('intro-title').textContent, '', 'the page\'s own (Apple) heading is left as it is');
  let { facts, checks } = panel(page, { state: 'Ready' }, { route: 'wda' });
  assert.match(facts, /<dd class="fact-v">WDA<\/dd>/);
  assert.match(facts, /393 × 852 pt/);
  assert.match(checks, /WDA 运行中/);
  assert.match(page.el('nav-ids').innerHTML, /ProductType.*UDID/s);
  ({ checks } = panel(page, { state: 'NeedsSigning', signed_in: true }, null));
  assert.match(checks, /data-action="sign"/);
  ({ checks } = panel(page, { state: 'NeedsTrust', state_text: TRUST_TEXT, state_reason: 'x' }, null));
  assert.match(checks, /iphone-control setup --reconfigure/);
  assert.doesNotMatch(checks, />x</, 'the iOS checks keep their own hints');
  page.S.daemon = { state: 'Absent' };
  assert.match(page.stageNote(), /用数据线连接 iPhone 或 iPad。/);
  page.S.daemon = { state: 'NeedsTrust', device: { name: 'iPhone' }, state_text: TRUST_TEXT };
  assert.match(page.stageNote(), /还没设置好（配对、开发者模式）/);
  page.S.daemon = { state: 'WdaStarting', device: { name: 'iPhone' }, signed_in: true, last_error: 'boom' };
  assert.match(page.stageNote(), /WebDriverAgent 启动失败/);
  assert.match(page.stageNote(), /data-action="sign"/);
});
