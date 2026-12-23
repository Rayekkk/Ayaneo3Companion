// Overview navigation in LegionGo2Companion's style: pages survive QAM overlays, B and ‹ All Controls go back one
// page (asking first when a page has unsaved changes), back restores the opened row, and polling follows the tab's
// real visibility.
const test = require('node:test');
const assert = require('node:assert/strict');
const { harness, all, settle, find: harnessFind, findText } = require('./frontend_harness.cjs');

const state = {
  supported: true, device: 'AYANEO 3', version: '1.2.0',
  controller: { vibration: 'medium', ff_gain: 60, rgb_mode: 'solid', color: 'ff0000', brightness: 70 },
  module_left: { label: 'Gamepad', layout: '', code: null }, module_right: { label: 'Gamepad', layout: '', code: null },
  modules_connected: true, charge_bypass: false, audio_fix_enabled: false, button_fix_installed: false,
  tm_guard_enabled: true, screen_installed: false, screen_conflict: false, edid_game_nits: 0,
};
const find = (tree, predicate) => all(tree).find(predicate);

// A hardware page is named by the L1/R1 bar, About by its header.
const shows = (tree, title) => title === 'About' ? !!find(tree, n => n.props?.title === title && n.props?.back)
  : !!find(tree, n => n.props?.tabs?.some(tab => tab.id === n.props.active && tab.title === title));

const panel = () => {
  let intersecting = true;
  const shell = { observed: null, onBack: undefined, dialogs: [] };
  class FakeObserver {
    constructor(callback) { this.callback = callback; shell.observed = this; }
    observe() {} disconnect() { if (shell.observed === this) shell.observed = null; }
  }
  const element = { ownerDocument: { defaultView: { IntersectionObserver: FakeObserver } },
    getClientRects: () => intersecting ? [{}] : [] };
  const h = harness({
    keep: ['SectionLink', 'PageHeader'],
    responses: { get_state: () => ({ ok: true, state: structuredClone(state) }),
      get_settings: { ok: true, state: { enabled: true, running: { spl: 15, sppt: 25, fppt: 30, preset: 'balanced', game: false } } },
      get_battery_status: { ok: true, state: { available: true, percent: 80, status: 'Discharging', seconds_to_full: null, power_w: 8, source: 'none' } } },
    modules: {
      '@rayek/deckykit/frontend/tabs': { BumperTabs: 'BumperTabs' },
      '@rayek/deckykit/frontend/about': { AboutPage: 'AboutPage', UpdateSection: 'UpdateSection', INSTALL_HINT: '', UpdateController: class { dispose() {} } },
      './tdp': { TdpPage: 'TdpPage', startTdpWatcher() {}, stopTdpWatcher() {} },
      './device_pages': new Proxy({}, { get: (_, key) => key === 'controllerUnavailable' ? () => null : key }),
      './fan': { FanPage: 'FanPage', fanSummary: () => 'APU 45.0°C · 2000 RPM · Automatic', getFanState: async () => ({ supported: true }) },
      // The page shell with the element Steam would attach to its ref; it hands the test its B handler.
      '@rayek/deckykit/frontend/ui': {
        PageShell({ children, rootRef, onBack }) { if (rootRef) rootRef.current = element; shell.onBack = onBack; return children; },
        PageHeader() {}, SectionLink() {},
        confirmAction: (...args) => { shell.dialogs.push(args); },
        infoRow: (label, description) => ({ type: 'Field', props: { label, description } }),
        notify() {},
      },
    },
  });
  return { h, shell, hideTab: value => { intersecting = !value; } };
};

test('pages survive overlays, B goes back with the focus on the row, polling follows tab visibility', async () => {
  const { h, shell } = panel();
  const polling = () => h.intervals.some(timer => !timer.done && timer.ms === 1500);

  h.render(); await settle(); h.render(); await settle();
  const overview = h.render();
  assert.equal(shell.onBack, undefined, 'on the overview B is Steam\'s: it closes the menu');
  const titles = ['TDP', 'Fan Control', 'Vibration', 'Lighting', 'Key binding', 'Magic Modules', 'Battery', 'Audio', 'OLED display'];
  for (const title of titles) {
    const row = find(overview, n => n.props?.title === title && n.props?.onOpen);
    assert.ok(row, `overview row: ${title}`);
    assert.ok(row.props.icon, `${title} carries its section icon`);
  }
  assert.equal(find(overview, n => n.props?.title === 'About').props.description, 'Version 1.2.0 · updates');
  for (const title of [...titles, 'About']) {
    find(h.render(), n => n.props?.title === title && n.props?.onOpen).props.onOpen();
    for (let cycle = 0; cycle < 3; cycle++) {
      h.hide(); h.render();
      assert.ok(!polling(), 'hidden QAM does not poll');
      h.show();
      assert.ok(shows(h.render(), title),
        `${title} stays open after a dropdown, confirmation or QAM reopening`);
    }
    assert.equal(typeof shell.onBack, 'function', `B on ${title} goes back one page`);
    shell.onBack();
    const row = find(h.render(), n => n.props?.title === title && n.props?.onOpen);
    assert.equal(row.props.focus, true, `back restores focus to ${title}`);
    assert.ok(polling(), 'the visible overview polls');
  }
  assert.ok(shell.observed, 'the panel watches whether Steam shows the Decky tab');
  shell.observed.callback([{ isIntersecting: false }]); h.render();
  assert.ok(!polling(), 'a tab hidden behind another Quick Access tab stops polling');
  shell.observed.callback([{ isIntersecting: true }]); h.render();
  assert.ok(polling(), 'polling resumes when the tab is shown again');
});

test('leaving a page with unsaved changes asks "Discard changes?" first; Cancel stays, Discard leaves', async () => {
  const { h, shell } = panel();
  h.render(); await settle(); h.render(); await settle();
  for (const [title, page] of [['Fan Control', 'FanPage'], ['TDP', 'TdpPage']]) {
    find(h.render(), n => n.props?.title === title && n.props?.onOpen).props.onOpen();
    const guard = find(h.render(), n => n.type === page).props.guardLeave;
    assert.equal(typeof guard, 'function', `${title} reports its unsaved changes`);
    let lost = 'Your unsaved changes are lost.';
    guard(() => lost);
    shell.onBack();
    assert.equal(shell.dialogs.length, 1, 'B asks first');
    const [question, description, ok, onOK, options] = shell.dialogs.pop();
    assert.deepEqual(JSON.parse(JSON.stringify([question, description, ok, options])), ['Discard changes?', lost, 'Discard', { destructive: true }]);
    assert.ok(find(h.render(), n => n.type === page), 'Cancel (no answer) keeps the page with its edits');
    find(h.render(), n => n.props?.back === 'All Controls').props.onBack();
    assert.equal(shell.dialogs.length, 1, '‹ All Controls asks the same');
    shell.dialogs.pop();
    onOK();
    assert.ok(find(h.render(), n => n.props?.title === title && n.props?.onOpen), 'Discard goes back');
    // Nothing unsaved: back at once, no dialog.
    find(h.render(), n => n.props?.title === title && n.props?.onOpen).props.onOpen(); h.render();
    lost = null;
    shell.onBack();
    assert.equal(shell.dialogs.length, 0);
    assert.ok(find(h.render(), n => n.props?.title === title && n.props?.onOpen));
  }
});

test('L1/R1 walk the hardware pages in menu order; unsaved edits ask first, as for B', async () => {
  const { h, shell } = panel();
  h.render(); await settle(); h.render(); await settle();
  find(h.render(), n => n.props?.title === 'TDP' && n.props?.onOpen).props.onOpen();
  const bar = () => find(h.render(), n => n.props?.tabs).props;
  assert.deepEqual(Array.from(bar().tabs, tab => tab.id),
    ['tdp', 'fan', 'vibration', 'rgb', 'buttons', 'modules', 'battery', 'audio', 'screen'], 'About is outside');
  bar().onSelect('screen');
  assert.equal(bar().active, 'screen');
  bar().onSelect('fan');
  find(h.render(), n => n.type === 'FanPage').props.guardLeave(() => 'Lost.');
  bar().onSelect('vibration');
  assert.equal(bar().active, 'fan', 'unsaved edits keep the page');
  const [question, , , onOK] = shell.dialogs.pop();
  assert.equal(question, 'Discard changes?');
  find(h.render(), n => n.type === 'FanPage').props.guardLeave(null);  // the real page does this as it unmounts
  onOK();
  assert.equal(bar().active, 'vibration', 'Discard goes where the bumper pointed');
  bar().onSelect('fan');
  shell.onBack();
  assert.equal(find(h.render(), n => n.props?.title === 'Fan Control' && n.props?.onOpen).props.focus, true,
    'back lands on the row of the page reached with a bumper');
});

test('the panel harness finds nodes by type, label and visible text', () => {
  const tree = { type: 'PanelSection', props: { label: 'Fan Control', description: 'Cooling', children: [
    { type: 'ButtonItem', props: { label: 'Save', children: 'Save global curve' } },
    { type: 'SliderField', props: { label: 'Brightness', description: 'LED' } },
  ] } };
  assert.equal(harnessFind(tree, 'ButtonItem', 'Save').props.label, 'Save');
  assert.equal(findText(tree, 'Fan Control').type, 'PanelSection');
  assert.equal(findText(tree, 'Save global curve').type, 'ButtonItem');
  assert.equal(findText(tree, 'LED').type, 'SliderField');
});
