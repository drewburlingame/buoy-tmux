import { strict as assert } from 'node:assert';
import { js, loadFixture, session } from './tauri-ui-harness.js';

const demo = () => [
  { ...session(1, 'Demo Workspace / Old Floor / demo_shell', 'plain'),
    host: '', transport: 'local' as const, session: 'maestri-aaaaaaaa111122223333bbbbbbbbbbbb', socketName: 'default' },
  session(2, 'Ordinary demo shell', 'plain'),
];
const refreshResult = () => ({
  updated: [{ id: 's1', previousTitle: 'Demo Workspace / Old Floor / demo_shell',
    title: 'Demo Workspace / New Floor / demo_shell' }],
  unchanged: 0, unmatched: 0, skipped: 0, failedHosts: 0,
});
const lifecycle = () => js(`window.__invocations.filter(([name]) =>
  ['create_session','session_input','session_detach','session_close','session_kill','session_force_reconnect'].includes(name))`);

describe('Tauri UI: refresh Maestri metadata', () => {
  beforeEach(async () => {
    await browser.setWindowSize(1100, 800);
    await loadFixture(demo(), {}, {
      maestriRefresh: refreshResult(), delay: { refresh_maestri_metadata: 100 },
    });
  });

  it('updates saved titles and groups without replacing the terminal or sending lifecycle calls', async () => {
    assert.equal(await $('#refresh-maestri').isExisting(), true, 'sidebar refresh action exists');
    await js(`window.__refreshOriginalTerminal = document.querySelector('#term .xterm')`);
    const before = await lifecycle();
    await js(`(() => {
      document.getElementById('refresh-maestri').click();
      document.getElementById('refresh-maestri').click();
    })()`);
    assert.equal(await $('#refresh-maestri').isEnabled(), false);
    await browser.waitUntil(async () => js(`!document.getElementById('refresh-maestri').disabled`));
    assert.ok((await $('.session[data-id="s1"] .name').getAttribute('title'))?.includes('New Floor'));
    assert.equal(await js(`Array.from(document.querySelectorAll('.group-label')).some(el => el.textContent === 'Old Floor')`), false);
    assert.equal(await js(`Array.from(document.querySelectorAll('.group-label')).some(el => el.textContent === 'New Floor')`), true);
    assert.equal(await js(`window.__refreshOriginalTerminal === document.querySelector('#term .xterm')`), true);
    assert.equal(await js(`document.querySelector('.session.active').dataset.id`), 's1');
    assert.equal(await $('.session[data-id="s2"] .name').getText(), 'Ordinary demo shell');
    assert.equal(await js(`window.__invocations.filter(([name]) => name === 'refresh_maestri_metadata').length`), 1);
    assert.equal(await js(`window.__BUOY_UI_TEST__.fixture.sessions.find(s => s.id === 's1').title`),
      'Demo Workspace / New Floor / demo_shell');
    assert.deepEqual(await lifecycle(), before);
    assert.deepEqual(await js('window.__errs'), []);
  });

  it('reports failures without clearing titles and permits retry', async () => {
    await loadFixture(demo(), {}, {
      maestriRefresh: refreshResult(), reject: { refresh_maestri_metadata: 'Demo metadata unavailable' },
    });
    const before = await lifecycle();
    await $('#refresh-maestri').click();
    await browser.waitUntil(async () => js(`document.getElementById('status-message').textContent.includes('Demo metadata unavailable')`));
    assert.ok((await $('.session[data-id="s1"] .name').getAttribute('title'))?.includes('Old Floor'));
    assert.equal(await $('#refresh-maestri').isEnabled(), true);
    assert.deepEqual(await lifecycle(), before);
    await js(`delete window.__BUOY_UI_TEST__.fixture.backend.reject.refresh_maestri_metadata`);
    await $('#refresh-maestri').click();
    await browser.waitUntil(async () => js(`document.querySelector('.session[data-id="s1"] .name').title.includes('New Floor')`));
    assert.deepEqual(await lifecycle(), before);
  });

  it('does not overwrite a newer manual rename while metadata is pending', async () => {
    await loadFixture(demo(), {}, {
      maestriRefresh: refreshResult(), delay: { refresh_maestri_metadata: 500 },
    });
    await $('#refresh-maestri').click();
    await js(`document.querySelector('.session[data-id="s1"] .name').dispatchEvent(new KeyboardEvent('keydown', { key:'F2', bubbles:true }))`);
    await browser.waitUntil(async () => js(`!!document.querySelector('.rename-input')`));
    await js(`(() => {
      const input = document.querySelector('.rename-input');
      input.value = 'Demo Workspace / Custom Floor / demo_custom';
      input.dispatchEvent(new Event('input', { bubbles:true }));
      input.dispatchEvent(new KeyboardEvent('keydown', { key:'Enter', bubbles:true, cancelable:true }));
    })()`);
    await browser.waitUntil(async () => js(`!document.getElementById('refresh-maestri').disabled`));
    assert.equal(await $('.session[data-id="s1"] .name').getText(), 'demo_custom');
    assert.ok((await $('.session[data-id="s1"] .name').getAttribute('title'))?.includes('Custom Floor'));
    assert.deepEqual(await js('window.__errs'), []);
  });

  it('reports missing metadata and preserves sidebar preferences and collapsed groups', async () => {
    await loadFixture(demo(), {}, {
      maestriRefresh: { updated: [], unchanged: 0, unmatched: 1, skipped: 0, failedHosts: 1 },
    });
    await js(`document.querySelector('.session-group-toggle').click()`);
    const preferences = await js(`localStorage.getItem('buoy.sidebar.v1')`);
    await $('#refresh-maestri').click();
    await browser.waitUntil(async () => js(`!document.getElementById('refresh-maestri').disabled`));
    assert.equal(await js(`localStorage.getItem('buoy.sidebar.v1')`), preferences);
    assert.equal(await js(`document.querySelector('.session-group-toggle').getAttribute('aria-expanded')`), 'false');
    assert.ok(await js(`document.getElementById('status-message').textContent.includes('unmatched 1')`));
    assert.ok(await js(`document.getElementById('status-message').textContent.includes('host lookup(s) unavailable')`));
    assert.equal(await js(`document.querySelector('.session[data-id="s1"] .name').title.includes('Old Floor')`), true);
    await js(`localStorage.removeItem('buoy.sidebar.v1')`);
  });
});
