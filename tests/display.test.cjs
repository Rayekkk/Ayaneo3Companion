// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// The OLED display page: restarting Gaming Mode closes a running game, so it asks first.
const test = require('node:test');
const assert = require('node:assert/strict');
const { harness, all, settle } = require('./frontend_harness.cjs');

const state = {
  supported: true, device: 'AYANEO 3', version: '2.0.0',
  controller: { vibration: 'medium', ff_gain: 60, rgb_mode: 'solid', color: 'ff0000', brightness: 70 },
  module_left: { label: 'Gamepad', layout: '', code: null }, module_right: { label: 'Gamepad', layout: '', code: null },
  modules_connected: true, screen_installed: true, screen_conflict: false, screen_restart_needed: true,
  screen_native: false, screen_fix_enabled: true, edid_patched: true, edid_game_nits: 800,
};

const openPage = async () => {
  const dialogs = [];
  const h = harness({
    keep: ['SectionLink'],
    ui: { ConfirmModal: 'ConfirmModal', showModal: dialog => { dialogs.push(dialog); } },
    responses: {
      get_state: () => ({ ok: true, state: structuredClone(state) }),
      get_settings: { ok: true, state: { enabled: false } },
      restart_game_mode: { ok: true, state: { ...state, screen_restart_needed: false } },
    },
    modules: {
      '@rayek/deckykit/frontend/tabs': { BumperTabs: 'BumperTabs' },
      './tdp': { TdpPage: 'TdpPage', startTdpWatcher() {}, stopTdpWatcher() {} },
      './fan': { FanPage: 'FanPage', fanSummary: () => '', getFanState: async () => ({ supported: true }) },
    },
  });
  h.render(); await settle(); h.render(); await settle();
  all(h.render()).find(n => n.props?.title === 'OLED display' && n.props?.onOpen).props.onOpen();
  const button = () => all(h.render()).find(n => n.type === 'ButtonItem' && n.props.children === 'Restart');
  return { h, dialogs, button, restarts: () => h.calls.filter(call => call.name === 'restart_game_mode').length };
};

test('Restart Gaming Mode says that games close and runs only after the confirmation', async () => {
  const { dialogs, button, restarts } = await openPage();
  button().props.onClick(); await settle();
  assert.equal(restarts(), 0, 'the button alone restarts nothing');
  assert.equal(dialogs.length, 1);
  const { type, props } = dialogs[0];
  assert.equal(type, 'ConfirmModal');
  assert.equal(props.strTitle, 'Restart Gaming Mode?');
  assert.match(props.strDescription, /Running games will close/);
  assert.deepEqual([props.strOKButtonText, props.strCancelButtonText, props.bDestructiveWarning], ['Restart', 'Cancel', true]);
  props.onCancel?.(); await settle();
  assert.equal(restarts(), 0, 'Cancel restarts nothing');
  button().props.onClick();
  dialogs[1].props.onOK(); await settle();
  assert.equal(restarts(), 1);
});

test('the restart is offered only while gamescope shows another definition', async () => {
  state.screen_restart_needed = false;
  try {
    assert.equal((await openPage()).button(), undefined);
  } finally {
    state.screen_restart_needed = true;
  }
});
