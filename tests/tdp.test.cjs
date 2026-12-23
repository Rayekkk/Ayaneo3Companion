// Exercise the real TDP page with delayed responses and game/visibility changes.
// Ported from LegionGo2Companion's frontend_tdp_recovery.cjs: no Extras and no battery presets here.
const fs = require('node:fs'), path = require('node:path');
const test = require('node:test');
const assert = require('node:assert/strict');
const { harness, all, settle } = require('./frontend_harness.cjs');

const MAX = { spl: 30, sppt: 43, fppt: 45 };
const caps = { min: 5, max: MAX, tdp_available: true, owner: 'RyzenAdj', readback: false, helper_retry_available: false };
// Helper missing: nothing can be written until it is downloaded.
const noHelper = { ...caps, tdp_available: false, tdp_error: 'The verified RyzenAdj helper is unavailable: offline',
  helper_retry_available: true };
const profile = (spl, ac = false) => ({ exists: true,
  profile: { spl: spl * 1000, sppt: (spl + 3) * 1000, fppt: (spl + 8) * 1000, preset: 'custom' },
  ac_separate: ac, ac_profile: { spl: (spl + 2) * 1000, sppt: (spl + 5) * 1000,
    fppt: (spl + 10) * 1000, ac_preset: 'custom' } });
const ok = state => ({ ok: true, state });
const settings = (spl, sppt, fppt, extra = {}) => ok({ enabled: true, spl, sppt, fppt, active_preset: 'custom', ...extra });
// Every RPC the page makes; result RPCs answer { ok: true } (the old harness's fallback).
const defaults = () => ({ is_ready: ok({ ready: true, error: '' }), get_settings: settings(15000, 18000, 23000),
  get_power_source: ok({ ac: false }), get_caps: ok(caps), get_tdp_info: { ok: true, values: {} },
  set_active_app: { ok: true }, set_panel_active: { ok: true }, reapply: { ok: true }, apply_tdp: { ok: true },
  set_game_ac_profile: { ok: true }, set_game_profile_active: { ok: true }, delete_game_profile: { ok: true },
  set_plugin_enabled: { ok: true }, set_advanced_tdp_control: { ok: true }, retry_helper: { ok: true } });

function mount(options = {}) {
  const router = { MainRunningApp: options.game ? { appid: options.game, display_name: `Game ${options.game}` } : null };
  const modals = [], deferrals = new Map();
  const responses = { ...defaults(),
    get_game_profile: id => ok(id === '222' ? profile(22, true) : options.firstProfile ?? profile(11)),
    ...options.responses };
  // defer(name, n): the next n calls of name wait for resolve()/refuse()/reject() instead of their answer.
  const table = new Proxy(responses, { has(target, name) {
    const left = deferrals.get(name) ?? 0;
    if (left > 0) { deferrals.set(name, left - 1); return false; }
    return name in target;
  } });
  const h = harness({ entry: 'src/tdp.tsx', component: 'TdpPage', keep: options.renderCpu ? [] : ['CpuPowerControlsSection'],
    globals: { console: { ...console, error() {}, warn() {}, info() {} } },
    ui: { Router: router, findModuleExport() {}, showModal: node => { modals.push(node); } }, responses: table });
  // The backend gets the foreground game at once, and from then on only when it changes (the clock stands still).
  h.advance(60000);
  if (options.visible === false) h.hide();
  h.exports.startTdpWatcher();
  const settled = call => { assert.ok(call && !call.settled, 'a pending call'); call.settled = true; return call; };
  return { calls: h.calls, timers: h.timers, intervals: h.intervals, toasts: h.toasts, modals, responses,
    render: () => h.render(), get writes() { return h.writes; },
    defer(name, count = 1) { deferrals.set(name, count); },
    pending(name) { const call = h.calls.find(c => c.name === name && !c.settled); assert.ok(call, `pending RPC ${name}`); return call; },
    resolve(call, value) { settled(call).resolve(value); },
    /** The backend refuses: { ok: false, error }. */
    refuse(call, message = 'old game request failed') { settled(call).resolve({ ok: false, error: message }); },
    /** Decky itself fails: the promise rejects. */
    reject(call, message) { settled(call).reject(new Error(message)); },
    async game(id) { router.MainRunningApp = id ? { appid: id, display_name: `Game ${id}` } : null;
      h.tick(2000); await settle(); h.render(); await settle(); return h.render(); },
    visible(value) { if (value) h.show(); else h.hide(); return h.render(); },
    advance: ms => h.advance(ms), fire: maxMs => h.fire(maxMs), tick: ms => h.tick(ms), emit: (...args) => h.emit(...args),
    /** The menu closed and opened again, while the watcher goes on. */
    reopen() { h.remount(); },
    unmount() { h.unmount(); h.exports.stopTdpWatcher(); },
  };
}
const find = (tree, predicate) => all(tree).find(predicate);
const field = (tree, label) => find(tree, n => n.props?.label === label);
const buttonText = n => Array.isArray(n.props?.children) ? n.props.children.join('') : n.props?.children;
const button = (tree, name) => find(tree, n => n.type === 'ButtonItem' && buttonText(n) === name);
// The first read's error (ui.tsx statusPlaceholder: the text in an alert under "TDP status unavailable").
const failure = tree => field(tree, 'TDP status unavailable')?.props.description.props.children;
const cpu = tree => find(tree, n => typeof n.type === 'function' && n.type.name === 'CpuPowerControlsSection');
const scopeMenu = tree => find(tree, n => n.type === 'DropdownItem' && /^Settings for /.test(n.props?.label));
const chooseScope = (h, value) => scopeMenu(h.render()).props.onChange({ data: value });
const PRESETS = ['silent', 'balanced', 'performance', 'custom'];
const LABELS = { silent: 'Silent', balanced: 'Balanced', performance: 'Performance', custom: 'Custom' };
// The selected preset's button is marked "> " and disabled.
const presetButton = (view, key) => button(view, LABELS[key]) ?? button(view, `> ${LABELS[key]}`);
const pickPreset = (h, key) => presetButton(h.render(), key).props.onClick();
const enableDescription = h => field(h.render(), 'Enable TDP control').props.description;
async function ready(h) { h.render(); await settle(); h.render(); await settle(); return h.render(); }
const count = (h, name) => h.calls.filter(c => c.name === name).length;
const pendingCalls = (h, name) => h.calls.filter(c => c.name === name && !c.settled);

test('game changes only show profiles; the backend applies them from set_active_app', async () => {
  const h=mount({game:111});await ready(h);assert.ok(field(h.render(),'Sustained power · 11 W'));
  const stale=button(h.render(),'Apply for Game 111');assert.ok(stale);
  h.responses.get_settings=settings(29000,34000,39000);
  await h.game(222);await settle();assert.ok(field(h.render(),'Sustained power · 22 W'));assert.ok(cpu(h.render()));
  stale.props.onClick();await settle();
  await h.game(null);await settle();assert.ok(field(h.render(),'Sustained power · 29 W'));
  assert.equal(cpu(h.render()).props.appId,'');
  assert.equal(count(h,'apply_tdp'),0,'neither the switch nor the stale old-game handler writes limits');
  assert.deepEqual(h.calls.filter(c=>c.name==='set_active_app').map(c=>c.args[0]),['111','222','']);
  h.unmount();
});
test('a change of the game says that it drops limits that were not applied, and only then', async () => {
  const h = mount({ responses: { get_settings: () => ok({ enabled: true, spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'custom', advanced_tdp_control: true }) } });
  await ready(h);
  const dropped = () => h.toasts.filter(t => t.body === 'Unsaved limits dropped: the game changed.').length;
  await h.game(111); await settle(); await h.game(null); await settle(); assert.equal(dropped(), 0);
  field(h.render(), 'Sustained power · 15 W').props.onChange(18); h.render();
  await h.game(222); await settle(); assert.equal(dropped(), 1);
  h.unmount();
});
test('a set_active_app that never answers does not stop later game reports', async () => {
  const h = mount(); await ready(h); h.defer('set_active_app');
  const before = count(h, 'set_active_app');
  const reported = () => h.calls.filter(c => c.name === 'set_active_app').slice(before).map(c => c.args[0]);
  await h.game(111); await h.game(222);
  assert.deepEqual(reported(), ['111'], 'waits for the call in flight');
  const hung = h.pending('set_active_app'); h.defer('set_active_app'); h.advance(20000); await h.game(222);
  assert.deepEqual(reported(), ['111', '222']);
  h.resolve(hung, { ok: true }); await settle(); await h.game(null);
  assert.deepEqual(reported(), ['111', '222'], 'an answer to the one given up does not end the wait for the next');
  h.unmount();
});
test('a late answer about an earlier game does not bring its page back', async () => {
  const h = mount(); await ready(h);
  h.defer('set_active_app'); await h.game(111); const late = h.pending('set_active_app');
  h.advance(20000); await settle(); await h.game(222);
  assert.ok(field(h.render(), 'Sustained power · 22 W'));
  h.resolve(late, { ok: true }); await settle(); h.render(); await settle();
  assert.ok(field(h.render(), 'Sustained power · 22 W'));
  h.unmount();
});
test('the page hears of a game also when the first answer about it was lost', async () => {
  const h = mount(); await ready(h);
  h.defer('set_active_app'); await h.game(111);
  assert.equal(field(h.render(), 'Sustained power · 11 W'), undefined);
  h.advance(20000); await h.game(111);
  assert.ok(field(h.render(), 'Sustained power · 11 W'));
  h.unmount();
});
test('a page opened on a game whose report was lost follows the end of that game', async () => {
  for (const [first, lost, power] of [[undefined, 111, 15], [111, 222, 11]]) {
    const h = mount({ game: first }); await ready(h);
    h.defer('set_active_app'); await h.game(lost); h.reopen(); await ready(h);
    assert.equal(scopeMenu(h.render()).props.label, `Settings for Game ${lost}`);
    await h.game(first); h.advance(20000); await ready(h);
    assert.ok(field(h.render(), `Sustained power · ${power} W`));
    assert.equal(scopeMenu(h.render())?.props.label, first && `Settings for Game ${first}`);
    h.unmount();
  }
});
test('capability changes cannot complete an unadopted global read', async () => {
  const retrying = {...caps,helper_retry_available:true};
  const h = mount({game:111,responses:{get_caps:ok(retrying)}}); await ready(h);
  h.defer('get_settings'); await h.game(null); const old = h.pending('get_settings');
  h.defer('get_settings', 2);
  h.responses.get_caps = ok(noHelper);
  h.tick(5000); await settle(); h.render(); await settle();
  assert.equal(cpu(h.render()),undefined);
  const unavailable = pendingCalls(h,'get_settings').at(-1);
  h.responses.get_caps = ok(retrying);
  h.tick(5000); await settle(); h.render(); await settle();
  assert.equal(cpu(h.render()),undefined);
  const fresh = pendingCalls(h,'get_settings').at(-1);
  h.resolve(old,settings(16000,19000,24000));
  h.resolve(unavailable,settings(18000,21000,26000));
  await settle(); assert.equal(cpu(h.render()),undefined);
  h.resolve(fresh,settings(29000,34000,39000));
  await settle(); assert.ok(field(h.render(),'Sustained power · 29 W'));
  assert.ok(cpu(h.render())); assert.equal(count(h,'apply_tdp'),0);
  h.unmount();
});
test('game CPU context and helper recovery are available while the helper is missing', async () => {
  const h = mount({game:111,responses:{get_caps:ok(noHelper)}});
  const view = await ready(h);
  assert.equal(field(view,'Could not load profile'),undefined); assert.equal(cpu(view).props.appId,'111');
  const recovery=button(view,'Retry helper download'); assert.equal(recovery.props.disabled,false);
  h.responses.get_caps=ok(caps); recovery.props.onClick(); await settle(); assert.equal(count(h,'retry_helper'),1); h.unmount();
});
test('helper recovery remains available after profile read failure', async () => {
  const h=mount({game:111,responses:{get_caps:ok(noHelper),
    get_game_profile:()=>{throw Error('profile read offline');}}}); await ready(h);
  assert.ok(field(h.render(),'Could not load profile')); assert.equal(cpu(h.render()),undefined);
  const recovery=button(h.render(),'Retry helper download'); assert.equal(recovery.props.disabled,false);
  recovery.props.onClick(); await settle(); assert.equal(count(h,'retry_helper'),1); h.unmount();
});
test('a refused helper retry shows its reason on the button', async () => {
  const h=mount({game:111,responses:{get_caps:ok(noHelper),retry_helper:{ok:false,error:'GitHub is unreachable'}}}); await ready(h);
  button(h.render(),'Retry helper download').props.onClick(); await settle();
  assert.equal(button(h.render(),'Retry helper download').props.description,'GitHub is unreachable');
  assert.equal(h.toasts.at(-1).body,'GitHub is unreachable'); h.unmount();
});
test('first readiness failure is actionable and double retry is coalesced', async () => {
  const h = mount(); h.defer('is_ready'); h.render(); h.reject(h.pending('is_ready'), 'Decky offline'); await settle();
  const view = h.render(); assert.match(failure(view), /Decky offline/);
  const retry = button(view, 'Try again'); assert.ok(retry);
  h.defer('is_ready'); retry.props.onClick(); retry.props.onClick(); await settle();
  assert.equal(count(h, 'is_ready'), 2);
  h.resolve(h.pending('is_ready'), ok({ ready: true, error: '' })); await settle();
  assert.ok(field(h.render(), 'Enable TDP control')); assert.equal(button(h.render(), 'Try again'), undefined);
  h.unmount();
});
test('a refused readiness check shows the backend error', async () => {
  const h = mount({ responses: { is_ready: { ok: false, error: 'This device is not an AYANEO 3' } } }); await ready(h);
  assert.match(failure(h.render()), /not an AYANEO 3/); h.unmount();
});
test('lost TDP settings are reset after a confirmation, and only then offered', async () => {
  let lost = true;
  const h = mount({ responses: { is_ready: () => ok({ ready: !lost, error: lost ? 'TDP settings recovery failed' : '', settings_lost: lost }),
    reset_tdp_settings: () => { lost = false; return { ok: true }; } } }); await ready(h);
  button(h.render(), 'Reset TDP settings').props.onClick();
  assert.equal(count(h, 'reset_tdp_settings'), 0, 'nothing happens before the confirmation');
  const dialog = h.modals.at(-1).props; assert.equal(dialog.strTitle, 'Reset TDP settings?'); dialog.onOK(); await settle();
  assert.equal(count(h, 'reset_tdp_settings'), 1); assert.equal(h.toasts.at(-1).body, 'TDP settings were reset.');
  assert.ok(field(h.render(), 'Enable TDP control')); assert.equal(button(h.render(), 'Reset TDP settings'), undefined); h.unmount();
  const other = mount({ responses: { is_ready: { ok: false, error: 'This device is not an AYANEO 3' } } }); await ready(other);
  assert.equal(button(other.render(), 'Reset TDP settings'), undefined); other.unmount();
});
test('failed initial settings are shown before sibling reads finish', async () => {
  const h = mount(); h.defer('get_settings'); h.defer('get_power_source'); h.render(); await settle();
  h.refuse(h.pending('get_settings'), 'settings unreadable'); await settle();
  assert.match(failure(h.render()), /settings unreadable/);
  button(h.render(), 'Try again').props.onClick(); await settle();
  assert.equal(count(h, 'get_power_source'), 1, 'a still-running sibling read is not duplicated');
  h.resolve(h.pending('get_power_source'), ok({ ac: false })); await settle();
  button(h.render(), 'Try again').props.onClick(); await settle(); assert.ok(field(h.render(), 'Enable TDP control')); h.unmount();
});
test('automatic initialization retry is bounded and stops when hidden or unmounted', async () => {
  const h = mount({ responses: { is_ready: () => { throw Error('offline'); } } }); await ready(h);
  for (let i = 0; i < 5; i++) { h.fire(1000); await settle(); }
  assert.equal(count(h, 'is_ready'), 3);
  h.visible(false); h.fire(1000); await settle(); assert.equal(count(h, 'is_ready'), 3);
  h.visible(true); await settle(); assert.equal(count(h, 'is_ready'), 4);
  const queued = h.timers.filter(t => !t.done); h.unmount();
  assert.equal(h.timers.filter(t => !t.done).length, 0, 'unmount cancels readiness retries');
  queued.forEach(t => t.fn()); await settle(); assert.equal(count(h, 'is_ready'), 4);
  const hidden = mount({ visible: false }); hidden.render(); await settle(); assert.equal(count(hidden, 'is_ready'), 0); hidden.unmount();
});
for (const failure of [false, true]) test(`old "This game" ${failure ? 'failure' : 'missing profile'} cannot change the new game`, async () => {
  const h = mount({ game: 111, firstProfile: { exists: false } }); await ready(h);
  h.defer('get_game_profile'); chooseScope(h, 'game'); await settle();
  const old = h.pending('get_game_profile'); await h.game(222);
  const before = JSON.stringify(h.render()), toasts = h.toasts.length;
  failure ? h.refuse(old) : h.resolve(old, ok({ exists: false })); await settle();
  assert.equal(JSON.stringify(h.render()), before); assert.equal(h.toasts.length, toasts);
  assert.equal(scopeMenu(h.render()).props.selectedOption, 'game_ac'); h.unmount();
});
for (const failure of [false, true]) test(`old "Global" ${failure ? 'failure' : 'success'} cannot change the new game`, async () => {
  const h = mount({ game: 111 }); await ready(h); h.defer('set_game_profile_active');
  chooseScope(h, 'global'); await settle(); const old = h.pending('set_game_profile_active');
  await h.game(222); const before = JSON.stringify(h.render()), settingsReads = count(h, 'get_settings'), toasts = h.toasts.length;
  failure ? h.refuse(old) : h.resolve(old, { ok: true }); await settle();
  assert.equal(JSON.stringify(h.render()), before); assert.equal(count(h, 'get_settings'), settingsReads);
  assert.equal(h.toasts.length, toasts); h.unmount();
});
test('global settings read after choosing Global cannot overwrite the next game', async () => {
  const h = mount({ game: 111 }); await ready(h); h.defer('get_settings');
  chooseScope(h, 'global'); await settle(); const old = h.pending('get_settings');
  await h.game(222); const before = JSON.stringify(h.render());
  h.resolve(old, ok({ enabled: true, spl: 49000, sppt: 50000, fppt: 50000 })); await settle();
  assert.equal(JSON.stringify(h.render()), before); h.unmount();
});
for (const failure of [false, true]) test(`old preset ${failure ? 'failure' : 'success'} cannot restore old sliders or status`, async () => {
  const h = mount({ game: 111 }); await ready(h); h.defer('apply_tdp');
  pickPreset(h, 'performance'); await settle(); const old = h.pending('apply_tdp');
  await h.game(222); const before = JSON.stringify(h.render()), toasts = h.toasts.length;
  failure ? h.refuse(old) : h.resolve(old, { ok: true }); await settle();
  assert.equal(JSON.stringify(h.render()), before); assert.equal(h.toasts.length, toasts); h.unmount();
});
test('old advanced-control refresh and AC errors are scoped to the requested game', async () => {
  const h = mount({ game: 111 }); await ready(h);
  h.defer('get_settings'); field(h.render(), 'Separate boost limits').props.onChange(true); await settle();
  const oldRead = h.pending('get_settings'); await h.game(222); const before = JSON.stringify(h.render());
  h.resolve(oldRead, ok({ enabled: true, spl: 49000, sppt: 50000, fppt: 50000 })); await settle();
  assert.equal(JSON.stringify(h.render()), before);
  h.defer('set_game_ac_profile'); chooseScope(h, 'game'); await settle();
  const oldAc = h.pending('set_game_ac_profile'); await h.game(111); const next = JSON.stringify(h.render()), toasts = h.toasts.length;
  h.reject(oldAc, 'old game request failed'); await settle(); assert.equal(JSON.stringify(h.render()), next); assert.equal(h.toasts.length, toasts); h.unmount();
});
test('returning to the same app and unmounting do not revive old responses', async () => {
  const h = mount({ game: 111 }); await ready(h); h.defer('apply_tdp'); pickPreset(h, 'performance');
  const old = h.pending('apply_tdp'); await h.game(222); await h.game(111); const before = JSON.stringify(h.render());
  h.resolve(old, { ok: true }); await settle(); assert.equal(JSON.stringify(h.render()), before);
  h.defer('apply_tdp'); pickPreset(h, 'performance'); const pending = h.pending('apply_tdp');
  h.unmount(); const writes = h.writes; h.resolve(pending, { ok: true }); await settle(); assert.equal(h.writes, writes);
});
test('an old failure that lands after the Router changed does not reach the new game', async () => {
  const h = mount({ game: 111 }); await ready(h);
  h.defer('set_game_profile_active'); chooseScope(h, 'global'); await settle();
  const old = h.pending('set_game_profile_active'); h.defer('set_active_app'); await h.game(222);
  h.refuse(old); await settle(); // Router changed before its backend report completed.
  h.resolve(h.pending('set_active_app'), { ok: true }); await settle(); h.render(); await settle();
  assert.doesNotMatch(JSON.stringify(h.render()), /old game request failed/);
  assert.equal(h.toasts.length, 0); h.unmount();
});
test('old initial snapshot is discarded and the new game initializes from a fresh snapshot', async () => {
  const h = mount({ game: 111 }); h.defer('get_settings'); h.render(); await settle(); const old = h.pending('get_settings');
  await h.game(222); h.resolve(old, ok({ enabled: true, spl: 49000, sppt: 50000, fppt: 50000 })); await settle();
  h.render(); await settle(); const view = h.render();
  assert.ok(field(view, 'Sustained power · 22 W')); assert.equal(count(h, 'is_ready'), 2); h.unmount();
});
test('a power read from before the game transition cannot change the new game context', async () => {
  const h = mount({ game: 111 }); await ready(h); h.visible(false); h.defer('get_power_source'); h.visible(true);
  await settle(); const old = h.pending('get_power_source'); await h.game(222); const before = JSON.stringify(h.render());
  h.resolve(old, ok({ ac: true })); await settle(); assert.equal(JSON.stringify(h.render()), before); h.unmount();
});
test('unavailable TDP disables writes but exposes fresh-profile helper retry and CPU game scope', async () => {
  const h = mount({ game: 111, responses: { get_caps: ok(noHelper) } }); await ready(h);
  let view = h.render(); assert.equal(field(view, 'Enable TDP control').props.disabled, false, 'it can be turned off');
  assert.equal(enableDescription(h), "On · Companion can't set the limits now.");
  assert.equal(button(view, 'Apply for Game 111').props.disabled, true);
  assert.ok(PRESETS.every(key => presetButton(view, key).props.disabled), 'every preset button is disabled');
  assert.match(field(view, 'TDP control unavailable').props.description, /offline/);
  assert.ok(button(view, 'Retry helper download')); assert.ok(cpu(view));
  const applies = count(h, 'apply_tdp');
  assert.equal(scopeMenu(view).props.disabled, false);
  chooseScope(h, 'global'); await settle(); view = h.render();
  assert.equal(cpu(view).props.appId, '');
  h.responses.get_game_profile = ok({ ...profile(11), active: false });
  chooseScope(h, 'game'); await settle(); view = h.render();
  assert.deepEqual(h.calls.filter(c => c.name === 'set_game_profile_active').map(c => Array.from(c.args)), [['111', false], ['111', true]],
    'without TDP the profile is still turned off and on: its CPU settings run');
  assert.equal(cpu(view).props.appId, '111'); assert.equal(count(h, 'apply_tdp'), applies);
  h.defer('retry_helper'); const retry = button(view, 'Retry helper download'); retry.props.onClick(); retry.props.onClick();
  assert.equal(count(h, 'retry_helper'), 1);
  h.responses.get_caps = ok(caps); h.resolve(h.pending('retry_helper'), { ok: true }); await settle();
  assert.equal(field(h.render(), 'Enable TDP control').props.disabled, false); h.unmount();
});
test('TDP control is turned off also while nothing sets the limits, and on only once something does', async () => {
  const h = mount({ responses: { get_caps: ok(noHelper) } }); await ready(h);
  field(h.render(), 'Enable TDP control').props.onChange(false); await settle();
  assert.deepEqual(h.calls.filter(c => c.name === 'set_plugin_enabled').map(c => Array.from(c.args)), [[false]]);
  const toggle = field(h.render(), 'Enable TDP control').props;
  assert.deepEqual([toggle.checked, toggle.disabled], [false, true]);
  assert.match(toggle.description, /^Off · /); h.unmount();
});
test('on battery the page says where the boosts are held', async () => {
  const saved = { enabled: true, spl: 30000, sppt: 43000, fppt: 45000, active_preset: 'performance' };
  const h = mount({ responses: { get_settings: ok(saved), get_caps: ok({ ...caps, battery_max: { spl: 30, sppt: 35, fppt: 40 } }) } });
  await ready(h);
  const note = () => presetButton(h.render(), 'performance').props.description;
  assert.equal(note(), 'Performance · 30 W (boost 43/45 W). On battery, boosts are held to 35/40 W.');
  h.emit('power_source', { ac: true });
  assert.equal(note(), 'Performance · 30 W (boost 43/45 W)'); h.unmount();
  const older = mount({ responses: { get_settings: ok(saved) } }); await ready(older);
  assert.equal(presetButton(older.render(), 'performance').props.description, 'Performance · 30 W (boost 43/45 W)'); older.unmount();
  const g = mount({ game: 222, responses: { get_power_source: ok({ ac: true }), get_caps: ok({ ...caps, battery_max: { spl: 30, sppt: 35, fppt: 40 } }),
    get_game_profile: () => ok(separateProfile({ spl: 30, sppt: 43, fppt: 45 }, 'performance', { spl: 30, sppt: 43, fppt: 45 }, 'performance')) } });
  await ready(g);
  assert.doesNotMatch(presetButton(g.render(), 'performance').props.description, /battery/);
  field(g.render(), 'Edit settings for').props.onChange({ data: 'battery' });
  assert.match(presetButton(g.render(), 'performance').props.description, /On battery/, 'the half that runs on battery'); g.unmount();
});
test('background helper capability is adopted by one visible read and hidden reads are ignored', async () => {
  const h = mount({ responses: { get_caps: ok(noHelper) } }); await ready(h);
  h.defer('get_caps'); h.tick(5000); h.tick(5000); await settle();
  assert.equal(count(h, 'get_caps'), 2); const old = h.pending('get_caps'); h.visible(false);
  h.resolve(old, ok(caps)); await settle(); assert.equal(button(h.render(), 'Apply').props.disabled, true);
  const reads = count(h, 'get_caps'); h.tick(5000); assert.equal(count(h, 'get_caps'), reads);
  h.responses.get_caps = ok(caps); h.visible(true); h.tick(5000); await settle();
  assert.equal(button(h.render(), 'Apply').props.disabled, false); h.render();
  assert.equal(h.intervals.filter(t => !t.done && t.ms === 5000).length, 0); h.unmount();
});
test('a capability reply without availability keeps TDP usable', async () => {
  const legacy = mount({ responses: { get_caps: ok({}) } }); await ready(legacy);
  assert.equal(field(legacy.render(), 'Enable TDP control').props.disabled, false); legacy.unmount();
});
test('pending game profile blocks stale Apply and accepts the fresh saved profile', async () => {
  const h = mount({ game: 111 }); await ready(h);
  const oldApply = button(h.render(), 'Apply for Game 111').props.onClick;
  h.defer('get_game_profile'); await h.game(222);
  const before = count(h, 'apply_tdp'), view = h.render();
  assert.equal(scopeMenu(view).props.selectedOption, 'global');
  const apply = find(view, n => n.type === 'ButtonItem' && /Apply|Save/.test(n.props?.children));
  assert.equal(apply.props.disabled, true);
  apply.props.onClick(); oldApply(); await settle();
  assert.equal(count(h, 'apply_tdp'), before);
  h.resolve(h.pending('get_game_profile'), ok(profile(22, true))); await settle();
  assert.ok(field(h.render(), 'Sustained power · 22 W'));
  assert.equal(button(h.render(), 'Apply for Game 222').props.disabled, false);
  h.unmount();
});
test('missing game profile adopts fresh global limits and never inherits the old game', async () => {
  const h = mount({ game: 111 }); await ready(h);
  h.responses.get_game_profile = () => ok({ exists: false });
  h.responses.get_settings = settings(15000, 18000, 23000);
  await h.game(222); const view = h.render();
  assert.equal(scopeMenu(view).props.selectedOption, 'global');
  assert.equal(button(view, 'Delete profile for Game 222'), undefined, 'nothing to delete');
  assert.ok(field(view, 'Sustained power · 15 W'));
  button(view, 'Apply').props.onClick(); await settle();
  const last = h.calls.filter(c => c.name === 'apply_tdp').at(-1);
  assert.deepEqual(Array.from(last.args), [15000, 18000, 23000, '', 'custom', '222']);
  h.unmount();
});
test('failed profile read blocks writes and an explicit retry restores the editor', async () => {
  const h = mount({ game: 111 }); await ready(h);
  h.responses.get_game_profile = () => ({ ok: false, error: 'profile offline' });
  await h.game(222); const view = h.render();
  assert.match(field(view, 'Could not load profile').props.description, /profile offline/);
  const before = count(h, 'apply_tdp');
  const apply = find(view, n => n.type === 'ButtonItem' && /Apply/.test(n.props?.children));
  apply.props.onClick(); await settle();
  assert.equal(count(h, 'apply_tdp'), before); assert.equal(cpu(view), undefined);
  h.responses.get_game_profile = () => ok(profile(22, true));
  button(view, 'Retry profile').props.onClick(); button(view, 'Retry profile').props.onClick();
  h.render(); await settle(); h.render(); await settle();
  assert.ok(field(h.render(), 'Sustained power · 22 W')); assert.ok(cpu(h.render())); h.unmount();
});
test('a game without a profile, or with the chosen one already on, only shows its CPU settings without TDP', async () => {
  for (const stored of [{ exists: false }, { ...profile(11), active: false }]) {
    const h = mount({ game: 111, firstProfile: stored, responses: { get_caps: ok(noHelper) } }); await ready(h);
    assert.equal(scopeMenu(h.render()).props.selectedOption, 'global');
    if (stored.exists) h.responses.get_game_profile = ok(profile(11)); // turned on elsewhere meanwhile
    chooseScope(h, 'game'); await settle();
    assert.equal(cpu(h.render()).props.appId, '111');
    assert.equal(count(h, 'set_game_profile_active'), 0); h.unmount();
  }
  const h = mount({ game: 111, firstProfile: { ...profile(11), active: false },
    responses: { get_caps: ok(noHelper), set_game_profile_active: { ok: false, error: 'Could not verify the owner' } } });
  await ready(h); chooseScope(h, 'game'); await settle();
  assert.equal(scopeMenu(h.render()).props.selectedOption, 'global');
  assert.equal(scopeMenu(h.render()).props.description, 'Could not verify the owner'); h.unmount();
});
test('Global turns off a profile that a CPU change made while the page was open, without TDP', async () => {
  const h = mount({ game: 111, firstProfile: { exists: false }, responses: { get_caps: ok(noHelper) } }); await ready(h);
  chooseScope(h, 'game'); await settle(); h.render();
  h.responses.get_game_profile = ok(profile(11)); // as the backend keeps it from the first CPU change on
  chooseScope(h, 'global'); await settle();
  assert.deepEqual(h.calls.filter(c => c.name === 'set_game_profile_active').map(c => Array.from(c.args)), [['111', false]]);
  assert.equal(scopeMenu(h.render()).props.selectedOption, 'global'); h.unmount();
});
test('CPU battery and AC profile selection works without a TDP provider', async () => {
  const h = mount({ game: 222, responses: { get_caps: ok(noHelper) } });
  let view = await ready(h);
  assert.equal(scopeMenu(view).props.selectedOption, 'game_ac');
  const source = () => field(h.render(), 'Edit settings for');
  assert.equal(source().props.disabled, false); assert.equal(source().props.selectedOption, 'battery');
  assert.equal(source().props.description, 'On battery now.');
  source().props.onChange({ data: 'charger' }); view = h.render();
  assert.equal(source().props.description, 'On battery now. Changes apply when you plug in.');
  assert.equal(cpu(view).props.appId, '222'); assert.equal(cpu(view).props.acProfile, true);
  source().props.onChange({ data: 'battery' }); view = h.render();
  assert.equal(cpu(view).props.acProfile, false); assert.equal(count(h, 'apply_tdp'), 0);
  assert.equal(count(h, 'set_game_ac_profile'), 0); h.unmount();
});
test('the power summary never presents draft limits before profile confirmation', async () => {
  const h = mount({ game: 111 }); h.defer('get_game_profile'); await ready(h);
  assert.equal(enableDescription(h), 'Reading profile…');
  h.resolve(h.pending('get_game_profile'), ok(profile(13))); await settle();
  assert.equal(enableDescription(h), 'Game 111: Custom · 13 W');
  h.defer('get_game_profile'); await h.game(222);
  assert.equal(enableDescription(h), 'Reading profile…');
  h.resolve(h.pending('get_game_profile'), ok(profile(22, true))); await settle();
  assert.equal(enableDescription(h), 'Game 222: Custom · 22 W');
  h.emit('tdp_info', { ok: true, values: { package_draw: 9.44 } });
  assert.equal(enableDescription(h), 'Game 222: Custom · 22 W · drawing 9.4 W');
  h.emit('power_source', { ac: true });
  assert.equal(enableDescription(h), 'Game 222: Custom · 24 W · drawing 9.4 W', 'on charger the charger values run');
  h.unmount();
  const off = mount({ responses: { get_settings: ok({ enabled: false, spl: 15000, sppt: 18000, fppt: 23000 }) } }); await ready(off);
  assert.equal(enableDescription(off), 'Off · Companion sets no limits. Any it set before stay until the console restarts.'); off.unmount();
});
test('an unexpected error answer to the live reading keeps the last one', async () => {
  const h = mount({ responses: { get_tdp_info: { ok: false, error: 'Unexpected error. Details are in the Decky log.' } } });
  await ready(h);
  h.emit('tdp_info', { ok: true, values: { package_draw: 7 } });
  h.visible(false); h.visible(true); await settle();
  assert.match(enableDescription(h), /drawing 7\.0 W$/); h.unmount();
});
test('late profile metadata cannot revive an earlier visit to the same app or an unmounted page', async () => {
  const h = mount({ game: 111 }); h.defer('get_game_profile'); await ready(h);
  const old = h.pending('get_game_profile'); await h.game(222); await h.game(111);
  const before = JSON.stringify(h.render()), applies = count(h, 'apply_tdp');
  h.resolve(old, ok(profile(49))); await settle();
  assert.equal(JSON.stringify(h.render()), before); assert.equal(count(h, 'apply_tdp'), applies);
  h.defer('get_game_profile'); await h.game(222); const pending = h.pending('get_game_profile');
  h.unmount(); const writes = h.writes, mutations = count(h, 'apply_tdp');
  h.resolve(pending, ok(profile(49))); await settle();
  assert.equal(h.writes, writes); assert.equal(count(h, 'apply_tdp'), mutations);
});
test('missing profile plus failed global read stays blocked until fresh retry', async () => {
  const h = mount({ game: 111 }); await ready(h);
  h.responses.get_game_profile = () => ok({ exists: false });
  h.responses.get_settings = () => { throw Error('global settings unavailable'); };
  await h.game(222); let view = h.render();
  assert.match(field(view, 'Could not load profile').props.description, /global settings unavailable/);
  assert.equal(cpu(view), undefined);
  h.responses.get_settings = settings(15000, 18000, 23000);
  button(view, 'Retry profile').props.onClick(); h.render(); await settle(); view = h.render();
  assert.equal(scopeMenu(view).props.selectedOption, 'global');
  assert.ok(field(view, 'Sustained power · 15 W')); assert.ok(cpu(view)); h.unmount();
});
test('Global keeps the game profile unused and This game turns it back on', async () => {
  const h = mount({ game: 111 }); await ready(h);
  assert.equal(scopeMenu(h.render()).props.selectedOption, 'game');
  assert.equal(scopeMenu(h.render()).props.description, 'Only Game 111 uses these settings.');
  h.responses.get_settings = settings(29000, 34000, 39000);
  chooseScope(h, 'global'); await settle();
  assert.deepEqual(h.calls.filter(c => c.name === 'set_game_profile_active').map(c => Array.from(c.args)), [['111', false]]);
  assert.equal(count(h, 'delete_game_profile'), 0, 'turning the profile off never deletes it');
  let view = h.render();
  assert.equal(scopeMenu(view).props.description, 'Game 111 uses Global settings, shared by all games.');
  assert.ok(field(view, 'Sustained power · 29 W')); assert.equal(cpu(view).props.appId, '');
  assert.ok(button(view, 'Delete profile for Game 111'), 'the unused profile can still be deleted');
  assert.deepEqual(h.toasts.map(t => [t.title, t.body]), [['TDP', 'Game 111 uses Global settings.']]);
  chooseScope(h, 'game'); await settle(); view = h.render();
  assert.deepEqual(h.calls.filter(c => c.name === 'set_game_profile_active').map(c => Array.from(c.args)), [['111', false], ['111', true]]);
  assert.ok(field(view, 'Sustained power · 11 W')); assert.equal(cpu(view).props.appId, '111');
  assert.equal(count(h, 'apply_tdp'), 0, 'the backend applies the chosen profile itself');
  h.unmount();
  const unused = mount({ game: 111, firstProfile: { ...profile(11), active: false } }); await ready(unused);
  assert.equal(scopeMenu(unused.render()).props.selectedOption, 'global', 'an unused profile is not shown as active');
  assert.ok(field(unused.render(), 'Sustained power · 15 W'));
  assert.ok(button(unused.render(), 'Delete profile for Game 111')); unused.unmount();
});
test('a refused write keeps the editor and shows the backend message on the control', async () => {
  const h = mount({ game: 111, responses: { set_game_profile_active: { ok: false, error: 'Profile store is read-only' } } }); await ready(h);
  chooseScope(h, 'global'); await settle();
  assert.equal(scopeMenu(h.render()).props.description, 'Profile store is read-only');
  assert.equal(scopeMenu(h.render()).props.selectedOption, 'game');
  assert.equal(h.toasts.at(-1).body, 'Profile store is read-only'); h.unmount();
});
test('deleting a game profile asks first', async () => {
  const h = mount({ game: 111 }); await ready(h);
  button(h.render(), 'Delete profile for Game 111').props.onClick(); await settle();
  assert.equal(count(h, 'delete_game_profile'), 0, 'nothing is deleted before OK');
  const asked = h.modals.at(-1).props;
  assert.deepEqual([asked.strTitle, asked.strDescription, asked.strOKButtonText], ['Delete profile for Game 111?',
    'Its power, CPU Boost and energy settings are removed. Game 111 will use Global settings.', 'Delete']);
  asked.onOK(); await settle();
  assert.deepEqual(h.calls.filter(c => c.name === 'delete_game_profile').map(c => c.args[0]), ['111']);
  const view = h.render();
  assert.equal(button(view, 'Delete profile for Game 111'), undefined);
  assert.equal(scopeMenu(view).props.selectedOption, 'global'); h.unmount();
});
test('a profile is deleted also while nothing sets the limits', async () => {
  const h = mount({ game: 111, responses: { get_caps: ok(noHelper) } }); await ready(h);
  const remove = button(h.render(), 'Delete profile for Game 111').props;
  assert.equal(remove.disabled, false); assert.equal(remove.description, undefined);
  remove.onClick(); h.modals.at(-1).props.onOK(); await settle();
  assert.deepEqual(h.calls.filter(c => c.name === 'delete_game_profile').map(c => c.args[0]), ['111']);
  assert.equal(button(h.render(), 'Delete profile for Game 111'), undefined);
  assert.equal(cpu(h.render()).props.appId, ''); h.unmount();
});
test('confirmations pressed while the panel is hidden still run once', async () => {
  // A confirmation takes focus from the Quick Access menu, so OK arrives while the panel is hidden.
  const h = mount({ game: 111 }); await ready(h);
  button(h.render(), 'Delete profile for Game 111').props.onClick(); let ok = h.modals.at(-1).props.onOK;
  h.visible(false); await settle(); ok(); ok(); await settle();
  assert.deepEqual(h.calls.filter(c => c.name === 'delete_game_profile').map(c => c.args[0]), ['111']);
  h.unmount();
  const draft = mount({ game: 111 }); await ready(draft);
  field(draft.render(), 'Sustained power · 11 W').props.onChange(14);
  chooseScope(draft, 'global'); ok = draft.modals.at(-1).props.onOK;
  draft.visible(false); await settle(); ok(); await settle();
  assert.equal(count(draft, 'set_game_profile_active'), 1, 'the discarded draft lets the scope change run');
  draft.unmount();
});
test('This game + charger keeps the stored charger values both ways', async () => {
  const h = mount({ game: 111 }); await ready(h);
  chooseScope(h, 'game_ac'); await settle();
  assert.deepEqual(Array.from(h.calls.filter(c => c.name === 'set_game_ac_profile').at(-1).args), ['111', 13000, 16000, 21000, true, '']);
  assert.ok(field(h.render(), 'Edit settings for'));
  h.responses.get_game_profile = () => ok(profile(11, true));
  chooseScope(h, 'game'); await settle();
  assert.deepEqual(Array.from(h.calls.filter(c => c.name === 'set_game_ac_profile').at(-1).args), ['111', 13000, 16000, 21000, false, '']);
  assert.equal(field(h.render(), 'Edit settings for'), undefined); h.unmount();
});
test('a refused switch of the TDP page goes back with the reason under it', async () => {
  for (const [label, name] of [['Enable TDP control', 'set_plugin_enabled'], ['Separate boost limits', 'set_advanced_tdp_control']]) {
    const h = mount({ responses: { [name]: { ok: false, error: 'disk full' } } }); await ready(h);
    const toggle = () => field(h.render(), label).props;
    assert.equal(toggle().checked, true);
    toggle().onChange(false); assert.equal(toggle().checked, false, 'as pressed until the answer'); await settle();
    assert.deepEqual([toggle().checked, toggle().description], [true, 'disk full'], label); h.unmount();
  }
});
test('a list of the TDP page is drawn anew when its choice was refused or cancelled', async () => {
  const h = mount({ game: 222, responses: { set_game_profile_active: { ok: false, error: 'disk full' } } }); await ready(h);
  const source = () => field(h.render(), 'Edit settings for');
  let key = scopeMenu(h.render()).key;
  const redrawn = () => { const old = key; key = scopeMenu(h.render()).key; return key !== old; };
  chooseScope(h, 'global'); await settle();
  assert.ok(redrawn(), 'refused');
  assert.equal(scopeMenu(h.render()).props.selectedOption, 'game_ac'); await settle();
  field(h.render(), 'Sustained power · 22 W').props.onChange(14); h.render();
  assert.ok(!redrawn(), 'not by an edit');
  chooseScope(h, 'global'); h.modals.at(-1).props.onCancel(); await settle();
  assert.ok(redrawn(), 'cancelled');
  source().props.onChange({ data: 'charger' }); h.modals.at(-1).props.onCancel(); await settle();
  assert.ok(redrawn()); assert.equal(source().key, key);
  assert.equal(source().props.selectedOption, 'battery');
  h.unmount();
});
test('an unsaved Custom draft asks before a scope change; a preset drops it silently', async () => {
  const h = mount({ game: 111 }); await ready(h);
  const custom = () => find(h.render(), n => n.type === 'PanelSection' && /^Custom limits/.test(n.props?.title));
  field(h.render(), 'Sustained power · 11 W').props.onChange(14);
  assert.equal(custom().props.title, 'Custom limits · unsaved');
  assert.equal(button(h.render(), 'Apply for Game 111').props.description, 'Unsaved changes');
  chooseScope(h, 'global'); await settle();
  assert.equal(count(h, 'set_game_profile_active'), 0, 'the draft is not dropped before OK');
  const asked = h.modals.at(-1).props;
  assert.deepEqual([asked.strTitle, asked.strDescription, asked.strOKButtonText],
    ['Discard unsaved changes?', "Your changes to these limits haven't been applied.", 'Discard']);
  asked.onOK(); await settle();
  assert.equal(count(h, 'set_game_profile_active'), 1);
  field(h.render(), 'Sustained power · 15 W').props.onChange(18);
  pickPreset(h, 'balanced'); await settle();
  assert.equal(h.modals.length, 1, 'a preset needs no confirmation');
  assert.deepEqual(Array.from(h.calls.filter(c => c.name === 'apply_tdp').at(-1).args), [15000, 25000, 30000, '', 'balanced', '111']);
  assert.equal(custom(), undefined); h.unmount();
});
test('Custom starts from the limits a preset replaced, as a draft inside the range', async () => {
  const own = (spl, sppt, fppt) => ({ custom_spl: spl * 1000, custom_sppt: sppt * 1000, custom_fppt: fppt * 1000 });
  let saved = { enabled: true, spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'balanced', advanced_tdp_control: true,
    ...own(22, 50, 60), running: { spl: 15, sppt: 25, fppt: 30, preset: 'balanced', game: false } };
  const responses = { get_settings: () => ok({ ...saved }),
    set_advanced_tdp_control: on => { saved = { ...saved, advanced_tdp_control: on }; return { ok: true }; } };
  const h = mount({ responses }); await ready(h);
  pickPreset(h, 'custom'); await settle(); let view = h.render();
  assert.equal(customSection(view).props.title, 'Custom limits · unsaved');
  assert.ok(field(view, 'Sustained power · 22 W')); assert.ok(field(view, 'Slow boost · +21 W')); assert.ok(field(view, 'Fast boost · +23 W'));
  assert.equal(count(h, 'apply_tdp'), 0, 'nothing runs before Apply');
  assert.equal(enableDescription(h), 'Global: Balanced · 15 W');
  // Another way to set boosts drops the draft: the preset still runs and Custom can be picked again.
  field(view, 'Separate boost limits').props.onChange(false); await settle();
  assert.equal(presetButton(h.render(), 'balanced').props.children, '> Balanced');
  pickPreset(h, 'custom'); await settle(); view = h.render();
  assert.ok(field(view, 'Sustained power · 22 W')); assert.equal(field(view, 'Slow boost · +10 W'), undefined);
  button(view, 'Apply').props.onClick(); await settle();
  assert.deepEqual(Array.from(h.calls.filter(c => c.name === 'apply_tdp').at(-1).args), [22000, 32000, 37000, '', 'custom', '']);
  h.unmount();
  // A game's battery and charger halves have their own; giving the draft up brings the preset back.
  const game = separateProfile({ spl: 15, sppt: 25, fppt: 30 }, 'balanced', { spl: 10, sppt: 15, fppt: 20 }, 'silent');
  Object.assign(game.profile, own(12, 14, 16)); Object.assign(game.ac_profile, own(18, 20, 22));
  const g = mount({ game: 222, responses: { get_game_profile: () => ok(game) } }); await ready(g);
  pickPreset(g, 'custom'); await settle(); assert.ok(field(g.render(), 'Sustained power · 12 W'));
  field(g.render(), 'Edit settings for').props.onChange({ data: 'charger' }); g.modals.at(-1).props.onOK(); await settle();
  pickPreset(g, 'custom'); await settle(); assert.ok(field(g.render(), 'Sustained power · 18 W'));
  field(g.render(), 'Edit settings for').props.onChange({ data: 'battery' }); g.modals.at(-1).props.onOK(); await settle();
  assert.equal(presetButton(g.render(), 'balanced').props.children, '> Balanced'); g.unmount();
  // Unreadable settings leave the preset's limits as the start.
  const lost = mount({ responses: { ...responses, get_settings: () => ok({ ...saved, advanced_tdp_control: true }) } }); await ready(lost);
  lost.responses.get_settings = { ok: false, error: 'offline' };
  pickPreset(lost, 'custom'); await settle(); view = lost.render();
  assert.equal(customSection(view).props.title, 'Custom limits'); assert.ok(field(view, 'Sustained power · 15 W')); lost.unmount();
});
test('Custom that was not applied gives way to the running preset, also without remembered limits', async () => {
  for (const edited of [true, false]) {
    const game = separateProfile({ spl: 10, sppt: 15, fppt: 20 }, 'silent', { spl: 15, sppt: 25, fppt: 30 }, 'balanced');
    const g = mount({ game: 222, responses: { get_game_profile: () => ok(game) } }); await ready(g);
    pickPreset(g, 'custom'); await settle();
    if (edited) field(g.render(), 'Sustained power · 10 W').props.onChange(12);
    const asked = g.modals.length;
    field(g.render(), 'Edit settings for').props.onChange({ data: 'charger' });
    assert.equal(g.modals.length - asked, edited ? 1 : 0);
    if (edited) g.modals.at(-1).props.onOK();
    await settle();
    field(g.render(), 'Edit settings for').props.onChange({ data: 'battery' }); await settle();
    assert.equal(presetButton(g.render(), 'silent').props.children, '> Silent', `edited: ${edited}`); g.unmount();
  }
  const saved = { enabled: true, spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'balanced', advanced_tdp_control: true };
  for (const edited of [true, false]) {
    const h = mount({ responses: { get_settings: () => ok(saved), set_advanced_tdp_control: { ok: true } } }); await ready(h);
    pickPreset(h, 'custom'); await settle();
    if (edited) field(h.render(), 'Sustained power · 15 W').props.onChange(18);
    field(h.render(), 'Separate boost limits').props.onChange(false); await settle();
    const [key, shown] = edited ? ['balanced', '> Balanced'] : ['custom', '> Custom'];
    assert.equal(presetButton(h.render(), key).props.children, shown); h.unmount();
  }
});
test('Discard confirmed after the game changed leaves the page of the next game alone', async () => {
  const silent = { spl: 10, sppt: 15, fppt: 20 };
  const split = separateProfile(silent, 'silent', { spl: 15, sppt: 25, fppt: 30 }, 'balanced');
  const h = mount({ game: 222, responses: { get_game_profile: app => ok(app === '222' ? split : { ...split, ac_separate: false }) } });
  await ready(h);
  pickPreset(h, 'custom'); await settle();
  field(h.render(), 'Sustained power · 10 W').props.onChange(12);
  field(h.render(), 'Edit settings for').props.onChange({ data: 'charger' });
  await h.game(111); await ready(h);
  pickPreset(h, 'custom'); await settle();
  field(h.render(), 'Sustained power · 10 W').props.onChange(14); h.render();
  h.modals.at(-1).props.onOK(); await settle();
  assert.ok(field(h.render(), 'Sustained power · 14 W'), 'its own draft stays');
  pickPreset(h, 'performance'); await settle();
  assert.equal(count(h, 'set_game_ac_profile'), 0);
  assert.equal(h.calls.findLast(c => c.name === 'apply_tdp').args[3], '111');
  h.unmount();
});
test('turning Separate boost limits off shows the saved limits, not the unsaved Custom draft', async () => {
  let saved = { enabled: true, spl: 18000, sppt: 24000, fppt: 31000, active_preset: 'custom', advanced_tdp_control: true };
  const h = mount({ responses: {
    get_settings: () => ok({ ...saved }),
    set_advanced_tdp_control: on => { saved = { ...saved, advanced_tdp_control: on }; return { ok: true }; },
  } });
  await ready(h);
  assert.ok(field(h.render(), 'Sustained power · 18 W'));
  assert.ok(field(h.render(), 'Slow boost · +6 W'));
  field(h.render(), 'Sustained power · 18 W').props.onChange(20);
  let view = h.render();
  assert.ok(field(view, 'Sustained power · 20 W'));
  assert.ok(field(view, 'Slow boost · +6 W'));
  assert.equal(customSection(view).props.title, 'Custom limits · unsaved');
  const reads = count(h, 'get_settings');
  field(view, 'Separate boost limits').props.onChange(false);
  await settle(); view = h.render();
  assert.equal(field(view, 'Separate boost limits').props.checked, false);
  assert.equal(customSection(view).props.title, 'Custom limits', 'the saved limits are shown as applied');
  assert.ok(field(view, 'Sustained power · 18 W'), 'the draft SPL is not presented as applied');
  assert.equal(field(view, 'Slow boost · +6 W'), undefined, 'the saved boost sliders are hidden in one-slider mode');
  assert.equal(enableDescription(h), 'Global: Custom · 18 W');
  assert.ok(count(h, 'get_settings') > reads, 'the saved limits come from the backend');
  assert.equal(count(h, 'apply_tdp'), 0);
  field(view, 'Separate boost limits').props.onChange(true);
  await settle(); view = h.render();
  assert.equal(field(view, 'Separate boost limits').props.checked, true);
  assert.ok(field(view, 'Slow boost · +6 W'), 'the stored Custom boosts return, not one-slider values');
  assert.ok(field(view, 'Fast boost · +13 W'));
  h.unmount();
});
test('a failed settings read after turning Separate boost limits off keeps the draft unsaved', async () => {
  let saved = { enabled: true, spl: 18000, sppt: 24000, fppt: 31000, active_preset: 'custom', advanced_tdp_control: true };
  let offline = false;
  const h = mount({ responses: {
    get_settings: () => offline ? { ok: false, error: 'settings offline' } : ok({ ...saved }),
    set_advanced_tdp_control: on => { saved = { ...saved, advanced_tdp_control: on }; return { ok: true }; },
  } });
  await ready(h);
  field(h.render(), 'Sustained power · 18 W').props.onChange(20);
  offline = true;
  field(h.render(), 'Separate boost limits').props.onChange(false);
  await settle(); const view = h.render();
  assert.equal(field(view, 'Separate boost limits').props.checked, false);
  assert.equal(field(view, 'Separate boost limits').props.description, 'settings offline');
  assert.ok(field(view, 'Sustained power · 20 W'));
  assert.equal(customSection(view).props.title, 'Custom limits · unsaved', 'without the saved answer the draft is not applied');
  h.unmount();
});
test('turning Separate boost limits off on a game charger shows its saved Custom limits, not the draft', async () => {
  let saved = { enabled: true, spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'balanced', advanced_tdp_control: true };
  const h = mount({ game: 222, responses: {
    get_power_source: ok({ ac: true }),
    get_settings: () => ok({ ...saved }),
    set_advanced_tdp_control: on => { saved = { ...saved, advanced_tdp_control: on }; return { ok: true }; },
    get_game_profile: () => ok(separateProfile({ spl: 16, sppt: 22, fppt: 29 }, 'custom', { spl: 20, sppt: 26, fppt: 33 }, 'custom')),
  } });
  let view = await ready(h);
  assert.equal(field(view, 'Edit settings for').props.selectedOption, 'charger');
  assert.ok(field(view, 'Slow boost · +6 W'));
  field(view, 'Sustained power · 20 W').props.onChange(22);
  view = h.render();
  assert.ok(field(view, 'Sustained power · 22 W'));
  assert.equal(customSection(view).props.title, 'Custom limits · unsaved');
  field(view, 'Separate boost limits').props.onChange(false);
  await settle(); view = h.render();
  assert.equal(field(view, 'Separate boost limits').props.checked, false);
  assert.equal(customSection(view).props.title, 'Custom limits');
  assert.ok(field(view, 'Sustained power · 20 W'), 'the charger keeps its saved SPL, not the draft');
  assert.equal(field(view, 'Slow boost · +6 W'), undefined);
  field(view, 'Edit settings for').props.onChange({ data: 'battery' }); view = h.render();
  assert.equal(presetButton(view, 'custom').props.children, '> Custom');
  assert.ok(field(view, 'Sustained power · 16 W'), 'the battery half keeps its own saved SPL');
  field(view, 'Separate boost limits').props.onChange(true);
  await settle(); view = h.render();
  assert.ok(field(view, 'Slow boost · +6 W'), 'the battery keeps its stored Custom boosts');
  assert.ok(field(view, 'Fast boost · +13 W'));
  h.unmount();
});
test('preset buttons apply on click; the selected one is marked and disabled; Custom applies nothing', async () => {
  const h = mount(); await ready(h);
  assert.equal(presetButton(h.render(), 'custom').props.children, '> Custom');
  assert.equal(presetButton(h.render(), 'custom').props.disabled, true);
  assert.equal(presetButton(h.render(), 'performance').props.disabled, false);
  pickPreset(h, 'performance'); await settle();
  assert.deepEqual(h.calls.filter(c => c.name === 'apply_tdp').map(c => Array.from(c.args).slice(0, 5)), [[30000, 43000, 45000, '', 'performance']]);
  assert.equal(h.toasts.at(-1).body, 'Performance applied.');
  const top = presetButton(h.render(), 'performance');
  assert.deepEqual([top.props.children, top.props.disabled, top.props.description], ['> Performance', true, 'Performance · 30 W (boost 43/45 W)']);
  assert.equal(presetButton(h.render(), 'custom').props.disabled, false);
  pickPreset(h, 'custom'); await settle();
  assert.equal(count(h, 'apply_tdp'), 1); assert.equal(presetButton(h.render(), 'custom').props.description, 'Set your own limits below.');
  assert.ok(button(h.render(), 'Apply')); h.unmount();
});
const PRESET_WATTS = { silent: { spl: 10, sppt: 15, fppt: 20 }, balanced: { spl: 15, sppt: 25, fppt: 30 },
  performance: { spl: 30, sppt: 43, fppt: 45 } };
const separateProfile = (battery, batteryPreset, charger, chargerPreset) => ({ exists: true,
  profile: { spl: battery.spl * 1000, sppt: battery.sppt * 1000, fppt: battery.fppt * 1000, preset: batteryPreset },
  ac_separate: true,
  ac_profile: { spl: charger.spl * 1000, sppt: charger.sppt * 1000, fppt: charger.fppt * 1000, ac_preset: chargerPreset } });
const customSection = view => find(view, n => n.type === 'PanelSection' && /^Custom limits/.test(n.props?.title));
test('the game profile on the charger shows the charger preset and its Custom limits', async () => {
  const h = mount({ game: 222, responses: { get_power_source: ok({ ac: true }),
    get_game_profile: () => ok(separateProfile(PRESET_WATTS.balanced, 'balanced', { spl: 20, sppt: 26, fppt: 33 }, 'custom')) } });
  let view = await ready(h);
  const source = () => field(h.render(), 'Edit settings for');
  assert.equal(source().props.selectedOption, 'charger');
  assert.equal(source().props.description, 'Plugged in now.');
  assert.equal(presetButton(view, 'custom').props.children, '> Custom');
  assert.equal(presetButton(view, 'custom').props.description, 'Set your own limits below.');
  assert.equal(presetButton(view, 'balanced').props.children, 'Balanced');
  assert.ok(field(view, 'Sustained power · 20 W'));
  assert.equal(cpu(view).props.acProfile, true);
  source().props.onChange({ data: 'battery' }); view = h.render();
  assert.equal(presetButton(view, 'balanced').props.children, '> Balanced');
  assert.equal(presetButton(view, 'balanced').props.description, 'Balanced · 15 W (boost 25/30 W)');
  assert.equal(customSection(view), undefined);
  assert.equal(cpu(view).props.acProfile, false);
  source().props.onChange({ data: 'charger' }); view = h.render();
  assert.equal(presetButton(view, 'custom').props.children, '> Custom');
  assert.ok(field(view, 'Sustained power · 20 W'));
  h.unmount();
});
test('switching "Edit settings for" switches the preset and note without a charger', async () => {
  const h = mount({ game: 222, responses: {
    get_game_profile: () => ok(separateProfile(PRESET_WATTS.balanced, 'balanced', PRESET_WATTS.performance, 'performance')) } });
  let view = await ready(h);
  const source = () => field(h.render(), 'Edit settings for');
  assert.equal(source().props.selectedOption, 'battery');
  assert.equal(source().props.description, 'On battery now.');
  assert.equal(presetButton(view, 'balanced').props.children, '> Balanced');
  source().props.onChange({ data: 'charger' }); view = h.render();
  assert.equal(source().props.selectedOption, 'charger');
  assert.equal(source().props.description, 'On battery now. Changes apply when you plug in.');
  assert.equal(presetButton(view, 'performance').props.children, '> Performance');
  assert.equal(presetButton(view, 'performance').props.description, 'Performance · 30 W (boost 43/45 W)');
  assert.equal(presetButton(view, 'balanced').props.children, 'Balanced');
  source().props.onChange({ data: 'battery' }); view = h.render();
  assert.equal(presetButton(view, 'balanced').props.children, '> Balanced');
  assert.equal(presetButton(view, 'performance').props.children, 'Performance');
  h.unmount();
});
test('a preset saved on the charger keeps the battery preset separate', async () => {
  const h = mount({ game: 222, responses: { get_power_source: ok({ ac: true }),
    get_game_profile: () => ok(separateProfile(PRESET_WATTS.balanced, 'balanced', PRESET_WATTS.performance, 'performance')) } });
  let view = await ready(h);
  assert.equal(presetButton(view, 'performance').props.children, '> Performance');
  pickPreset(h, 'silent'); await settle(); view = h.render();
  assert.deepEqual(Array.from(h.calls.filter(c => c.name === 'set_game_ac_profile').at(-1).args),
    ['222', 10000, 15000, 20000, true, 'silent']);
  assert.equal(presetButton(view, 'silent').props.children, '> Silent');
  assert.equal(presetButton(view, 'silent').props.description, 'Silent · 10 W (boost 15/20 W)');
  assert.equal(count(h, 'apply_tdp'), 0);
  field(view, 'Edit settings for').props.onChange({ data: 'battery' }); view = h.render();
  assert.equal(presetButton(view, 'balanced').props.children, '> Balanced');
  assert.equal(presetButton(view, 'silent').props.children, 'Silent');
  field(view, 'Edit settings for').props.onChange({ data: 'charger' }); view = h.render();
  assert.equal(presetButton(view, 'silent').props.children, '> Silent');
  h.unmount();
});
test('"This game + charger" on the charger starts with the charger preset', async () => {
  const h = mount({ game: 111, responses: { get_power_source: ok({ ac: true }),
    get_game_profile: () => ok({ exists: true,
      profile: { spl: 30000, sppt: 43000, fppt: 45000, preset: 'performance' },
      ac_separate: false,
      ac_profile: { spl: 20000, sppt: 26000, fppt: 33000, ac_preset: 'custom' } }) } });
  let view = await ready(h);
  assert.equal(presetButton(view, 'performance').props.children, '> Performance');
  assert.equal(customSection(view), undefined);
  chooseScope(h, 'game_ac'); await settle(); view = h.render();
  assert.equal(field(view, 'Edit settings for').props.selectedOption, 'charger');
  assert.equal(presetButton(view, 'custom').props.children, '> Custom');
  assert.ok(field(view, 'Sustained power · 20 W'));
  chooseScope(h, 'game'); await settle(); view = h.render();
  assert.equal(field(view, 'Edit settings for'), undefined);
  assert.equal(presetButton(view, 'performance').props.children, '> Performance');
  assert.equal(customSection(view), undefined);
  h.unmount();
});
test('the panel names what runs now from get_settings.running, and falls back without it', async () => {
  const saved = { enabled: true, spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'balanced' };
  const old = mount({ responses: { get_settings: ok(saved) } }); await ready(old);
  assert.match(enableDescription(old), /^Global: Balanced · 15 W/); old.unmount();
  const running = { spl: 12, sppt: 12, fppt: 20, preset: 'silent', game: false };
  const h = mount({ responses: { get_settings: ok({ ...saved, running }) } }); await ready(h);
  assert.match(enableDescription(h), /^Global: Silent · 12 W/);
  h.responses.get_settings = ok({ ...saved, running: { ...running, spl: 30, sppt: 43, fppt: 45, preset: 'performance' } });
  h.visible(false); await settle(); h.visible(true); await settle(); h.render();
  assert.match(enableDescription(h), /^Global: Performance · 30 W/);
  // gone at once after a change that worked, also of the same limits
  const held = value => { h.responses.get_settings = ok({ ...saved, running: { ...running, held: value } }); };
  held(false); h.visible(false); await settle(); h.visible(true); await settle();
  assert.match(enableDescription(h), /^Global: Silent · 12 W.* · not held by the firmware$/);
  held(true); pickPreset(h, 'silent'); await settle(); h.render(); await settle();
  assert.doesNotMatch(enableDescription(h), /not held/);
  h.unmount();
  const g = mount({ game: 111, responses: { get_settings: ok({ ...saved, running: { ...running, game: true, preset: 'custom', spl: 25 } }) } }); await ready(g);
  assert.match(enableDescription(g), /^Game 111: Custom · 25 W/); g.unmount();
});
test('every page ends with Show details', async () => {
  const h = mount({ game: 111 }); await ready(h);
  const last = () => { const rows = all(h.render()).filter(n => ['ButtonItem', 'ToggleField', 'SliderField', 'DropdownItem', 'Field'].includes(n.type)); return rows.at(-1); };
  assert.equal(last().props.children, 'Show details');
  last().props.onClick();
  assert.equal(last().props.label, 'Set by'); h.unmount();
});
test('CPU section: an unexpected backend error fails like a rejected call, a refusal keeps its controls', async () => {
  const controls = { ok: true, available: true, error: '', cpu_boost: { available: true, enabled: false, error: '' },
    epp: { available: true, value: 'balance_power', profiles: ['balance_power', 'power'], numeric_supported: false,
      numeric_value: null, min: 0, max: 255, error: '' } };
  const unexpected = { ok: false, error: 'Unexpected error. Details are in the Decky log.' };
  const section = responses => {
    const h = harness({ entry: 'src/tdp_cpu.tsx', component: 'CpuPowerControlsSection', responses,
      globals: { console: { ...console, error() {}, warn() {} } } });
    h.render(); return h;
  };
  const boost = h => field(h.render(), 'CPU Boost');

  const unreadable = section({ get_cpu_power_controls: unexpected }); await settle();
  assert.equal(boost(unreadable).props.description, 'CPU power controls are unavailable in this backend build.');
  assert.equal(boost(unreadable).props.disabled, true); unreadable.unmount();

  const failed = section({ get_cpu_power_controls: controls, set_cpu_boost: unexpected }); await settle();
  boost(failed).props.onChange(true); boost(failed); await settle();
  assert.equal(failed.toasts.at(-1).body, unexpected.error);
  assert.equal(failed.calls.filter(c => c.name === 'get_cpu_power_controls').length, 2, 'the controls are read again');
  assert.equal(boost(failed).props.checked, false); failed.unmount();

  const refused = section({ get_cpu_power_controls: controls,
    set_cpu_boost: { ...controls, ok: false, error: '', cpu_boost: { available: true, enabled: false, error: 'firmware refused' } } });
  await settle(); boost(refused).props.onChange(true); boost(refused); await settle();
  assert.equal(boost(refused).props.description, 'firmware refused', 'a refusal shows its control error');
  assert.equal(boost(refused).props.checked, false, 'and the switch goes back');
  assert.equal(refused.toasts.at(-1).body, 'firmware refused'); refused.unmount();
});
test('the rules and texts of tdp_model.ts', () => {
  const ts = require(path.join(__dirname, '..', 'node_modules/typescript'));
  const source = ts.transpileModule(fs.readFileSync(path.join(__dirname, '..', 'src/tdp_model.ts'), 'utf8'),
    { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020 } }).outputText;
  // Same realm as the assertions, so arrays and objects compare structurally.
  const T = { exports: {} }; new Function('module', 'exports', source)(T, T.exports); const M = T.exports;
  // No slider sequence breaks FPPT >= SPPT >= SPL or the ceilings.
  let seed = 7, t = M.fromAbsolute(15, 20, 25);
  const next = () => (seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648;
  for (let i = 0; i < 600; i++) {
    const c = i < 300 ? { spl: 20, sppt: 25, fppt: 30 } : MAX, v = Math.round(next() * 60) - 5, pick = Math.floor(next() * 3);
    t = pick === 0 ? M.withSpl(t, v, c, 5) : pick === 1 ? M.withSppt(t, v, c) : M.withFppt(t, v, c);
    const a = M.absolute(t);
    assert.ok(a.spl >= 5 && a.spl <= a.sppt && a.sppt <= a.fppt, `order ${JSON.stringify(a)}`);
    assert.ok(a.spl <= c.spl && a.sppt <= c.sppt && a.fppt <= c.fppt, `ceilings ${JSON.stringify(a)}`);
  }
  // Boost headroom reaches the ceilings at any SPL: SPPT up to 43 W even at 5 W sustained.
  assert.deepEqual({ ...M.absolute(M.withSppt(M.fromAbsolute(5, 5, 5), 99, MAX)) }, { spl: 5, sppt: 43, fppt: 43 });
  assert.deepEqual({ ...M.absolute(M.withFppt(M.fromAbsolute(5, 5, 5), 99, MAX)) }, { spl: 5, sppt: 5, fppt: 45 });
  assert.deepEqual({ ...M.absolute(M.simpleTuning(30, MAX, 5)) }, { spl: 30, sppt: 40, fppt: 45 });
  assert.deepEqual({ ...M.absolute(M.simpleTuning(10, MAX, 5)) }, { spl: 10, sppt: 20, fppt: 25 });
  assert.deepEqual(JSON.parse(JSON.stringify(M.PRESETS)), { silent: { spl: 10, sppt: 15, fppt: 20 }, balanced: { spl: 15, sppt: 25, fppt: 30 },
    performance: { spl: 30, sppt: 43, fppt: 45 } });
  const now = { spl: 25, sppt: 30, fppt: 35 };
  assert.equal(M.powerSummary(true, 'Game 1', 'Custom', now, 18.25), 'Game 1: Custom · 25 W · drawing 18.3 W');
  assert.equal(M.powerSummary(true, 'Global', 'Custom', now, null), 'Global: Custom · 25 W');
  assert.equal(M.powerSummary(true, 'Global', 'Custom', { ...now, held: false }, 18.25), 'Global: Custom · 25 W · drawing 18.3 W · not held by the firmware');
  assert.equal(M.powerSummary(false, 'Global', 'Custom', now, null), 'Off · Companion sets no limits. Any it set before stay until the console restarts.');
  assert.match(M.powerSummary(false, 'Game 1', 'Custom', now, null), /console restarts\. Game settings are paused\.$/);
  // A game's limits are named by their values; the saved name belongs to Global.
  assert.deepEqual({ ...M.activeLimits({ spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'balanced' }) },
    { spl: 15, sppt: 25, fppt: 30, global: true, label: 'Balanced' });
  assert.equal(M.activeLimits({ spl: 15000, sppt: 20000, fppt: 25000, active_spl: 30000, active_sppt: 43000,
    active_fppt: 45000, active_preset: 'custom' }).label, 'Performance');
  assert.equal(M.activeLimits({}), null);
  // The backend's `running` is taken as it is; an incomplete one falls back to the saved and active_* values.
  const run = { spl: 12, sppt: 12, fppt: 20, preset: 'silent', game: false };
  assert.deepEqual({ ...M.activeLimits({ spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'balanced', running: run }) },
    { spl: 12, sppt: 12, fppt: 20, global: true, label: 'Silent' });
  assert.equal(M.activeLimits({ spl: 1000, sppt: 2000, fppt: 3000, running: { ...run, game: true, preset: 'custom' } }).global, false);
  assert.equal(M.activeLimits({ spl: 15000, sppt: 25000, fppt: 30000, active_preset: 'balanced', running: { ...run, preset: 'x' } }).label, 'Balanced');
  assert.equal(M.runningNow({ running: { ...run, sppt: null } }), null);
  assert.equal(M.overviewSummary({ enabled: true, running: run }), 'Silent · 12 / 12 / 20 W');
  assert.equal(M.overviewSummary({ enabled: false, running: run }), 'Off');
  assert.deepEqual(M.tdpNotice(M.capsState({ tdp_available: false })),
    ['TDP control unavailable', 'The verified RyzenAdj helper is unavailable.']);
  assert.equal(M.tdpNotice(M.capsState(caps)), null);
  assert.equal(M.capsState({ ...caps, readback: true }).readback, true);
  // CPU Boost cannot change while its state is unknown.
  assert.equal(M.boostUsable({ available: true, enabled: null, error: '' }), false);
  assert.equal(M.boostNote({ available: true, enabled: null, error: '' }), 'The current state could not be read.');
  // One EPP scale; the panel steps by 10%; unknown is 50%, set by the system.
  const epp = { available: true, value: '64', numeric_value: null, numeric_supported: true, profiles: [], min: 0, max: 255, error: '' };
  assert.deepEqual([M.eppPercent(epp, 10), M.eppPercent(epp, 1)], [30, 25]);
  assert.equal(M.eppPercent({ ...epp, value: null }, 1), 50);
  assert.equal(M.eppNote({ ...epp, value: null }), 'Set by the system. Move the slider to choose.');
  assert.equal(M.eppNote({ ...epp, value: 'balance_power' }), M.EPP_PREFERENCE);
  assert.equal(M.eppValue(40), '102');
  assert.deepEqual(['default', 'performance', 'balance_performance', 'balance_power', 'power', 'low-power'].map(M.eppLabel),
    ['System default', 'Prefer CPU', 'Balanced · Prefer CPU', 'Balanced · Prefer GPU', 'Prefer GPU', 'Low power']);
  assert.equal(M.limitsText({ ok: true, values: { spl_limit: 20, sppt_limit: 25 } }), 'SPL 20 · SPPT 25 · FPPT – W');
  assert.equal(M.limitsText({ ok: true, values: { package_draw: 9 } }), '—', 'no readback, no limits shown');
  assert.equal(M.drawText({ ok: true, values: { package_draw: 9.44 } }), '9.4 W');
  assert.equal(M.drawText({ ok: false, error: 'not ready' }), '—', 'a failed reading shows no number');
});
test('a failed preset click keeps the Custom draft unsaved on the battery and charger', async () => {
  for (const mode of ['refused', 'rejected']) {
    const fail = (h, name) => {
      const call = h.pending(name);
      if (mode === 'refused') h.refuse(call, 'RyzenAdj refused'); else h.reject(call, 'Decky call failed');
    };
    const battery = mount({ responses: { get_settings: ok({ enabled: true, spl: 15000, sppt: 25000, fppt: 30000,
      active_preset: 'custom', advanced_tdp_control: true }) } });
    await ready(battery);
    field(battery.render(), 'Sustained power · 15 W').props.onChange(20);
    assert.equal(customSection(battery.render()).props.title, 'Custom limits · unsaved');
    battery.defer('apply_tdp'); pickPreset(battery, 'performance'); await settle();
    fail(battery, 'apply_tdp'); await settle();
    let view = battery.render();
    assert.equal(presetButton(view, 'custom').props.children, '> Custom', `${mode}: the battery preset returns`);
    assert.ok(field(view, 'Sustained power · 20 W'), `${mode}: the battery draft returns`);
    assert.equal(customSection(view).props.title, 'Custom limits · unsaved', `${mode}: the battery draft stays unsaved`);
    assert.equal(button(view, 'Apply').props.description, 'Unsaved changes');
    battery.unmount();

    const charger = mount({ game: 222, responses: { get_power_source: ok({ ac: true }),
      get_game_profile: () => ok(separateProfile(PRESET_WATTS.balanced, 'balanced',
        { spl: 20, sppt: 26, fppt: 33 }, 'custom')) } });
    await ready(charger);
    field(charger.render(), 'Sustained power · 20 W').props.onChange(22);
    assert.equal(customSection(charger.render()).props.title, 'Custom limits · unsaved');
    charger.defer('set_game_ac_profile'); pickPreset(charger, 'performance'); await settle();
    fail(charger, 'set_game_ac_profile'); await settle();
    view = charger.render();
    assert.equal(presetButton(view, 'custom').props.children, '> Custom', `${mode}: the charger preset returns`);
    assert.ok(field(view, 'Sustained power · 22 W'), `${mode}: the charger draft returns`);
    assert.equal(customSection(view).props.title, 'Custom limits · unsaved', `${mode}: the charger draft stays unsaved`);
    assert.equal(button(view, 'Apply for Game 222 on charger').props.description, 'Unsaved changes');
    field(view, 'Edit settings for').props.onChange({ data: 'battery' });
    assert.equal(charger.modals.at(-1).props.strTitle, 'Discard unsaved changes?', 'the restored draft can be discarded');
    charger.modals.at(-1).props.onOK(); await settle(); view = charger.render();
    assert.equal(field(view, 'Edit settings for').props.selectedOption, 'battery');
    field(view, 'Edit settings for').props.onChange({ data: 'charger' }); view = charger.render();
    assert.ok(field(view, 'Sustained power · 20 W'), `${mode}: Discard restores the charger's saved limits`);
    assert.equal(customSection(view).props.title, 'Custom limits');
    charger.unmount();
  }
});
test("a stale preset answer leaves the new game's Custom draft alone", async () => {
  for (const outcome of ['success', 'refused', 'rejected']) {
    const h = mount({ game: 111 }); await ready(h);
    field(h.render(), 'Sustained power · 11 W').props.onChange(13);
    h.defer('apply_tdp'); pickPreset(h, 'performance'); await settle();
    const old = h.pending('apply_tdp');
    await h.game(222);
    assert.equal(customSection(h.render()).props.title, 'Custom limits');
    field(h.render(), 'Sustained power · 22 W').props.onChange(24);
    assert.equal(customSection(h.render()).props.title, 'Custom limits · unsaved');
    const toasts = h.toasts.length;
    if (outcome === 'success') h.resolve(old, { ok: true });
    else if (outcome === 'refused') h.refuse(old, 'stale refusal');
    else h.reject(old, 'stale rejection');
    await settle(); const view = h.render();
    assert.equal(presetButton(view, 'custom').props.children, '> Custom', `${outcome}: the new preset stays`);
    assert.ok(field(view, 'Sustained power · 24 W'), `${outcome}: the new draft stays`);
    assert.equal(customSection(view).props.title, 'Custom limits · unsaved');
    assert.equal(h.toasts.length, toasts, `${outcome}: the stale answer shows no toast`);
    h.unmount();
  }
});
test('while a CPU debounce is pending every TDP write control is disabled', async () => {
  const controls = { ok: true, available: true, error: '', cpu_boost: { available: true, enabled: false, error: '' },
    epp: { available: true, value: '64', numeric_value: 64, numeric_supported: true, profiles: [], min: 0, max: 255, error: '' } };
  const h = mount({ game: 111, renderCpu: true, responses: {
    get_cpu_power_controls: controls, set_epp: controls } });
  await ready(h);
  await settle();
  let view = h.render();
  const energy = field(view, 'CPU energy preference');
  assert.ok(energy, 'the CPU section is shown');
  energy.props.onChange(40);
  view = h.render();
  assert.ok(PRESETS.every(key => presetButton(view, key).props.disabled), 'every preset button is disabled');
  assert.equal(button(view, 'Apply for Game 111').props.disabled, true);
  assert.equal(field(view, 'Separate boost limits').props.disabled, true);
  assert.equal(button(view, 'Delete profile for Game 111').props.disabled, true);
  assert.equal(field(view, 'Enable TDP control').props.disabled, true);
  assert.equal(scopeMenu(view).props.disabled, true);
  assert.equal(count(h, 'set_epp'), 0, 'the debounce has not written yet');
  h.fire(350); await settle();
  view = h.render();
  assert.equal(count(h, 'set_epp'), 1);
  assert.equal(button(view, 'Apply for Game 111').props.disabled, false);
  assert.ok(PRESETS.filter(key => key !== 'custom').every(key => !presetButton(view, key).props.disabled));
  assert.equal(field(view, 'Separate boost limits').props.disabled, false);
  assert.equal(button(view, 'Delete profile for Game 111').props.disabled, false);
  assert.equal(field(view, 'Enable TDP control').props.disabled, false);
  assert.equal(scopeMenu(view).props.disabled, false);
  h.unmount();
});
