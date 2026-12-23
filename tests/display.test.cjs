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

const openPage = async (extra = {}, answer) => {
  const dialogs = [];
  const h = harness({
    keep: ['SectionLink'],
    ui: { ConfirmModal: 'ConfirmModal', showModal: dialog => { dialogs.push(dialog); } },
    responses: {
      get_state: () => ({ ok: true, state: { ...structuredClone(state), ...extra } }),
      get_settings: { ok: true, state: { enabled: false } },
      set_screen_fix: () => ({ ok: true, state: { ...state, ...extra, ...answer } }),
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

test('the brightness games see is told as it is: corrected, off, another screen or not known yet', async () => {
  for (const [extra, label, text] of [
    [{}, 'HDR brightness corrected', "Games see AYANEO's advertised 800-nit maximum."],
    [{ screen_fix_enabled: false, screen_installed: false, edid_patched: false, edid_game_nits: 993 }, 'HDR brightness fix off',
      "Games see a 993-nit maximum. Turn the switch on to give games AYANEO's 800 nits on the built-in screen."],
    [{ screen_fix_enabled: false, screen_installed: false, edid_patched: false, edid_game_nits: 0 }, 'HDR brightness fix off',
      "Turn the switch on to give games AYANEO's 800 nits on the built-in screen."],
    [{ edid_patched: false, edid_game_nits: 1000 }, 'HDR brightness not corrected',
      'Games see a 1000-nit maximum. The fix is only for the built-in screen, where it takes a few seconds.'],
    // turned on, but the definition was deleted or replaced: nothing corrects it
    [{ screen_installed: false, edid_patched: false, edid_game_nits: 993 }, 'HDR brightness fix off',
      "Games see a 993-nit maximum. Turn the switch on to give games AYANEO's 800 nits on the built-in screen."],
    [{ screen_native: true, screen_installed: false, edid_patched: false, edid_game_nits: 993 }, 'HDR brightness not corrected',
      'Games see a 993-nit maximum. The fix is only for the built-in screen, where it takes a few seconds.'],
    [{ edid_patched: false, edid_game_nits: 0 }, 'Checking HDR brightness', 'Waiting for the display information from Gaming Mode.'],
  ]) {
    const { h } = await openPage(extra);
    assert.equal(all(h.render()).find(n => n.props?.label === label)?.props.description, text, label);
  }
});

test('a change of the display asks for a restart only when one is needed', async () => {
  for (const [enabled, answer, text] of [
    [true, { screen_restart_needed: true }, 'Display definition installed. Restart Gaming Mode.'],
    [true, { screen_restart_needed: false }, 'Display definition installed.'],
    [false, { screen_restart_needed: true }, 'Display definition removed. Restart Gaming Mode.'],
    [true, { screen_restart_needed: false, screen_native: true }, 'HDR brightness fix turned on.'],
    [false, { screen_restart_needed: false, screen_native: true }, 'HDR brightness fix turned off.'],
  ]) {
    const { h } = await openPage({}, answer);
    all(h.render()).find(n => n.props?.label === 'Install display definition').props.onChange(enabled); await settle();
    const shown = all(h.render()).flatMap(n => Object.values(n.props ?? {})).filter(v => typeof v === 'string');
    assert.ok(shown.some(v => v === text), `${text}: ${shown.filter(v => /definition|fix turned/.test(v))}`);
  }
});

test('the switch goes back when the question about another definition is cancelled', async () => {
  const { h, dialogs } = await openPage({ screen_installed: false, screen_conflict: true });
  const toggle = () => all(h.render()).find(n => n.type === 'ToggleField').props;
  toggle().onChange(true); assert.equal(toggle().checked, true); await settle();
  assert.equal(toggle().checked, true, 'as pressed while it asks');
  dialogs[0].props.onCancel(); await settle();
  assert.equal(toggle().checked, false);
  assert.equal(h.calls.some(call => call.name === 'set_screen_fix'), false);
  h.unmount();
});
