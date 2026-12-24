import { strict as assert } from 'node:assert';
import { js, loadFixture, session } from './tauri-ui-harness.js';

const rows = () => [
  { ...session(1, 'Demo Workspace / Old Floor / one', 'plain'), host: 'me@box', session: 'maestri-one', socketName: 'default' },
  { ...session(2, 'Demo Workspace / Old Floor / two', 'plain'), host: 'me@box', session: 'maestri-two', socketName: 'default' },
  { ...session(3, 'Demo Workspace / Old Floor / three', 'plain'), host: 'me@box', session: 'maestri-three', socketName: 'default' },
];
const added = (name: string, title: string, maestriOrphan = false) => (
  { socketName: 'default', name, created: 1700000000, windows: 1, title, maestriOrphan });
const syncReport = (over: Record<string, unknown> = {}) => ({
  tmuxPath: '/usr/bin/tmux', tmuxVersion: [3, 6], added: [], retitled: [], missing: [], restored: [], orphaned: [],
  unchanged: 0, skipped: 0, maestriKnown: true, ...over,
});
const backendCalls = () => js(`window.__invocations.filter(([name]) =>
  ['create_session','session_force_reconnect','session_retry','session_input'].includes(name)).length`);
const groupLabels = () => js(`Array.from(document.querySelectorAll('.group-label')).map(el => el.textContent)`);

describe('Tauri UI: load and refresh servers', () => {
  beforeEach(async () => { await browser.setWindowSize(1100, 800); });

  it('Load all imports every added session with its Maestri title and groups them', async () => {
    await loadFixture([], {}, { serverSync: { report: syncReport({ added: [
      added('maestri-a', 'Demo Workspace / New Floor / alpha'), added('maestri-b', 'Demo Workspace / New Floor / beta', true),
    ] }) } });
    await js(`localStorage.removeItem('buoy.servers.v1')`);
    await $('#new').click();
    await $('#f-import-mode').click();
    await js(`(() => { const h = document.getElementById('f-host'); h.value = 'me@box'; h.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    await $('#f-load-all').click();
    await browser.waitUntil(async () => js(`document.querySelectorAll('#sessions .session').length === 2`));
    assert.deepEqual(await groupLabels(), ['Demo Workspace', 'New Floor']);
    assert.equal(await js(`document.querySelectorAll('.session .sync-flag').length`), 1);
    assert.equal(await js(`document.querySelector('.session .sync-flag').textContent`), 'not in Maestri');
    assert.deepEqual(await js(`window.__invocations.find(([n]) => n === 'sync_server')[1]`), { kind: 'ssh', host: 'me@box' });
    assert.deepEqual(JSON.parse(await js(`localStorage.getItem('buoy.servers.v1')`)), [{ kind: 'ssh', host: 'me@box' }]);
    // Imports from a snapshot must never create a blank replacement for a session that vanished.
    assert.deepEqual(await js(`window.__invocations.filter(([n]) => n === 'create_session').map(([, a]) => a.meta.expectExisting)`),
      [true, true]);
    assert.deepEqual(await js('window.__errs'), []);
  });

  it('Refresh servers retitles, regroups, marks missing and not-in-Maestri, and adds new sessions', async () => {
    await loadFixture(rows(), {}, { serverSync: { report: syncReport({
      retitled: [{ id: 's1', previousTitle: 'Demo Workspace / Old Floor / one', title: 'Demo Workspace / New Floor / one' }],
      missing: ['s2'], orphaned: ['s3'],
      added: [added('maestri-new', 'Demo Workspace / New Floor / fresh')],
    }) } });
    await js(`localStorage.setItem('buoy.servers.v1', JSON.stringify([{ kind: 'ssh', host: 'me@box' }]))`);
    await $('#refresh-servers').click();
    await browser.waitUntil(async () => js(`document.querySelectorAll('#sessions .session').length === 4 && !document.getElementById('refresh-servers').disabled`));
    assert.ok((await $('.session[data-id="s1"] .name').getAttribute('title'))?.includes('New Floor'));
    assert.equal(await js(`document.querySelector('.session[data-id="s2"]').classList.contains('missing')`), true);
    assert.equal(await js(`document.querySelector('.session[data-id="s3"] .sync-flag').textContent`), 'not in Maestri');
    assert.equal(await js(`window.__BUOY_UI_TEST__.fixture.sessions.find(s => s.id === 's2').missing`), true);
    assert.ok(await js(`document.getElementById('status-message').textContent.startsWith('Servers: 1 added, 1 renamed/moved, 1 missing, 0 back, 1 not in Maestri')`));
    // A missing session never reaches the backend, however it is activated.
    const before = await backendCalls();
    await $('.session[data-id="s2"] .name').click();
    await js(`document.querySelector('.session[data-id="s2"]').click()`);
    await browser.pause(200);
    assert.equal(await backendCalls(), before);
    assert.ok(await js(`document.getElementById('status-message').textContent.includes('no longer exists')`));
    assert.deepEqual(await js('window.__errs'), []);
  });

  it('a missing row that is waiting for a restore still attempts the connect', async () => {
    await loadFixture(rows().slice(1, 2).map(row => ({ ...row, missing: true, restorePending: true })), {}, {});
    await $('.session[data-id="s2"] .name').click();
    await browser.waitUntil(async () => js(`window.__invocations.some(([n]) => n === 'create_session')`));
    assert.equal(await js(`document.getElementById('status-message').textContent.includes('no longer exists')`), false);
    assert.deepEqual(await js('window.__errs'), []);
  });

  it('a rejected sync changes nothing and says why', async () => {
    await loadFixture(rows(), {}, { serverSync: { report: syncReport() }, reject: { sync_server: 'Demo host unreachable' } });
    await js(`localStorage.setItem('buoy.servers.v1', JSON.stringify([{ kind: 'ssh', host: 'me@box' }]))`);
    const titles = await js(`Array.from(document.querySelectorAll('.session .name')).map(el => el.title)`);
    await $('#refresh-servers').click();
    await browser.waitUntil(async () => js(`document.getElementById('status-message').textContent.includes('Demo host unreachable')`));
    assert.deepEqual(await js(`Array.from(document.querySelectorAll('.session .name')).map(el => el.title)`), titles);
    assert.equal(await js(`document.querySelectorAll('.session.missing, .session .sync-flag').length`), 0);
    assert.equal(await $('#refresh-servers').isEnabled(), true);
  });

  it('explains itself when no server has been loaded', async () => {
    await loadFixture(rows(), {}, {});
    await js(`localStorage.removeItem('buoy.servers.v1')`);
    await $('#refresh-servers').click();
    await browser.waitUntil(async () => js(`document.getElementById('status-message').textContent.includes('Load a server first')`));
    assert.equal(await js(`window.__invocations.filter(([n]) => n === 'sync_server').length`), 0);
  });
});
