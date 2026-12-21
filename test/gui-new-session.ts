
// Creation, validation, and visual regressions for the New session form, driven through Buoy's
// real Tauri webview. Computed styles therefore come from the platform webview that ships to users.
import {
  createChecks, js, loadFixture, screenshotIfRequested, session,
} from './tauri-ui-harness.js';

const baseSessions = () => [
  session(1, 'native project'),
  session(2, 'plain project', 'plain'),
];

describe('Tauri UI: new session dialog', () => {
  const openDialog = () => js(`document.getElementById('new').click()`);
  const submitCreate = () => js(`document.getElementById('f-ok').click()`);
  const commandCalls = (command: string): Promise<UiTestInvocation[]> => js(
    `window.__invocations.filter((call) => call[0] === ${JSON.stringify(command)})`,
  );
  const newSessionCalls = async () => (await commandCalls('create_session')).filter(
    (call: UiTestInvocation) => !(call[1] && call[1].meta && call[1].meta.id),
  );

  beforeEach(async () => {
    await browser.setWindowSize(1000, 700);
    await loadFixture(baseSessions());
  });

  it('uses accessible icon controls for connection type', async () => {
    const { check, finish } = createChecks();
    await openDialog();
    const controls = await js(`['f-remote','f-local','f-ok'].map(id => {
      const el = document.getElementById(id); return { icon: !!el.querySelector('svg'), label: el.getAttribute('aria-label'), text: el.textContent.trim() };
    })`);
    check(controls.every((c: { icon: boolean; label: string; text: string }) => c.icon && c.label && !c.text),
      'TC-NS1 type and submit controls have visible icons and accessible labels');
    await $('#f-local').click();
    const state = await js(`({ kind: document.getElementById('f-kind').value,
      hostHidden: getComputedStyle(document.getElementById('remote-fields')).display === 'none',
      local: document.getElementById('f-local').getAttribute('aria-pressed') })`);
    check(state.kind === 'local' && state.hostHidden && state.local === 'true', 'TC-NS1 Local changes the form and selected state');
    await $('#f-remote').click();
    check(await js(`document.getElementById('f-kind').value`) === 'remote', 'TC-NS1 SSH restores the remote form');
    if (process.env.BUOY_GUI_SCREENSHOT) await screenshotIfRequested(null);
    finish();
  });

  it('validates, cancels, and resets transient dialog state', async () => {
    const { check, finish } = createChecks();
    await openDialog();
    await submitCreate();
    await browser.pause(50);

    const invalid = await js(`(() => ({
      open: document.getElementById('dialog').open,
      message: document.getElementById('f-err').textContent,
    }))()`);
    check(invalid.open, 'TC-NS2 blank remote host keeps the dialog open');
    check(invalid.message === 'Enter a host (user@host).',
      `TC-NS2 blank remote host shows a useful inline error (got ${JSON.stringify(invalid.message)})`);
    check((await newSessionCalls()).length === 0,
      'TC-NS2 validation prevents the backend create command');

    await js(`(() => {
      document.getElementById('f-control').click();
      document.querySelector('#form button[value="cancel"]').click();
    })()`);
    await browser.pause(50);
    check(await js(`document.getElementById('dialog').open`) === false,
      'TC-NS3 Cancel closes the dialog');
    check((await newSessionCalls()).length === 0,
      'TC-NS3 Cancel creates no session');

    await openDialog();
    const reopened = await js(`({
      native: document.getElementById('f-control').getAttribute('aria-checked'),
      message: document.getElementById('f-err').textContent,
    })`);
    check(reopened.native === 'true', 'TC-NS3 reopening restores Native tabs to its default');
    check(reopened.message === '', 'TC-NS3 reopening clears the previous validation error');
    finish();
  });

  it('filters host history and selects an entry before blur', async () => {
    const { check, finish } = createChecks();
    await loadFixture(baseSessions(), {}, {
      hosts: ['alice@production.example', 'bob@staging.example', 'ops@backup.example'],
    });
    await openDialog();
    await js(`document.getElementById('f-host').focus()`);
    await browser.waitUntil(async () => js(
      `document.querySelectorAll('#host-history.on li').length === 3`));
    check(JSON.stringify(await js(
      `Array.from(document.querySelectorAll('#host-history li')).map((node) => node.textContent)`))
      === JSON.stringify(['alice@production.example', 'bob@staging.example', 'ops@backup.example']),
    'TC-NS4 focusing Host shows backend history in recency order');

    await js(`(() => {
      const input = document.getElementById('f-host');
      input.value = 'staging';
      input.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    await browser.waitUntil(async () => js(
      `document.querySelectorAll('#host-history.on li').length === 1`));
    check(await js(`document.querySelector('#host-history li').textContent`)
      === 'bob@staging.example', 'TC-NS4 typing filters the host history');

    await js(`document.querySelector('#host-history li').dispatchEvent(new MouseEvent('mousedown', {
      bubbles: true, cancelable: true, button: 0,
    }))`);
    const selected = await js(`({
      value: document.getElementById('f-host').value,
      visible: document.getElementById('host-history').classList.contains('on'),
      focused: document.activeElement === document.getElementById('f-host'),
    })`);
    check(selected.value === 'bob@staging.example' && !selected.visible && selected.focused,
      `TC-NS4 selecting history fills, hides, and refocuses Host (got ${JSON.stringify(selected)})`);
    check((await commandCalls('list_hosts')).length >= 2,
      'TC-NS4 focus and filtering both use the Tauri list_hosts adapter');
    finish();
  });

  it('creates a trimmed remote session and adopts the backend result', async () => {
    const { check, finish } = createChecks();
    await loadFixture(baseSessions(), {}, {
      createSessionResult: {
        id: 'remote-created', session: 'dt-remote-created', mode: 'plain',
        tmuxPath: '/opt/homebrew/bin/tmux', tmuxVersion: [3, 5],
      },
    });
    await openDialog();
    await js(`(() => {
      document.getElementById('f-host').value = '  dev@example.test:2222  ';
      document.getElementById('f-title').value = '  deploy box  ';
      document.getElementById('f-control').click();
    })()`);
    await submitCreate();
    await browser.waitUntil(async () => js(
      `!!document.querySelector('#sessions .session[data-id="remote-created"]')`));

    const creates = await newSessionCalls();
    const sent = creates[0] && creates[0][1] && creates[0][1].meta;
    check(creates.length === 1, 'TC-NS5 remote creation invokes the backend exactly once');
    check(sent && sent.kind === 'remote' && sent.transport === 'ssh' && sent.mode === 'plain'
      && sent.title === 'deploy box' && sent.host === 'dev@example.test:2222'
      && Object.keys(sent).length === 5,
    `TC-NS5 remote metadata is trimmed and mapped correctly (got ${JSON.stringify(sent)})`);

    const ui = await js(`(() => { const row = document.querySelector(
      '#sessions .session[data-id="remote-created"]'); return {
        dialogOpen: document.getElementById('dialog').open,
        rows: document.querySelectorAll('#sessions .session').length,
        active: row.classList.contains('active'),
        title: row.querySelector('.name').textContent,
        sub: row.querySelector('.sub').textContent,
        tabsVisible: document.getElementById('tabs').classList.contains('on'),
        terminalMounted: !!document.querySelector('#term .xterm'),
      }; })()`);
    check(!ui.dialogOpen && ui.rows === 3 && ui.active,
      `TC-NS5 success closes the dialog and activates one new row (got ${JSON.stringify(ui)})`);
    check(ui.title === 'deploy box' && ui.sub.includes('dev@example.test:2222')
      && ui.sub.includes('tmux 3.5'),
    `TC-NS5 sidebar adopts the returned tmux metadata (got ${JSON.stringify(ui)})`);
    check(!ui.tabsVisible && ui.terminalMounted,
      'TC-NS5 backend plain-mode downgrade mounts one terminal without native tabs');
    finish();
  });

  it('creates a local session without leaking remote metadata', async () => {
    const { check, finish } = createChecks();
    await loadFixture(baseSessions(), {}, {
      createSessionResult: {
        id: 'local-created', session: 'dt-local-created', mode: 'local',
        tmuxPath: null, tmuxVersion: null,
      },
    });
    await openDialog();
    await js(`(() => {
      const kind = document.getElementById('f-kind');
      kind.value = 'local';
      kind.dispatchEvent(new Event('change', { bubbles: true }));
      document.getElementById('f-host').value = 'must-not-leak.example';
      document.getElementById('f-title').value = '';
    })()`);
    await submitCreate();
    await browser.waitUntil(async () => js(
      `!!document.querySelector('#sessions .session[data-id="local-created"]')`));

    const creates = await newSessionCalls();
    const sent = creates[0] && creates[0][1] && creates[0][1].meta;
    check(sent && sent.kind === 'local' && sent.transport === 'local' && sent.mode === 'control'
      && sent.title === 'local' && sent.host === '' && Object.keys(sent).length === 5,
    `TC-NS6 local metadata reaches the Tauri adapter (got ${JSON.stringify(sent)})`);
    const ui = await js(`(() => { const row = document.querySelector(
      '#sessions .session[data-id="local-created"]'); return {
        title: row.querySelector('.name').textContent,
        sub: row.querySelector('.sub').textContent,
        tabsVisible: document.getElementById('tabs').classList.contains('on'),
        terminalMounted: !!document.querySelector('#term .xterm'),
      }; })()`);
    check(ui.title === 'local' && ui.sub.startsWith('Local'),
      `TC-NS6 backend bare-pty downgrade renders as a local shell (got ${JSON.stringify(ui)})`);
    check(!ui.tabsVisible && ui.terminalMounted,
      'TC-NS6 bare local mode mounts one terminal without a tab strip');
    finish();
  });

  it('discovers and imports sessions from ordinary and Buoy tmux sockets', async () => {
    const { check, finish } = createChecks();
    const alreadyOpen = {
      ...session(3, 'existing shell'),
      host: 'dev@example.test',
      session: 'existing',
      socketName: 'default',
    };
    await loadFixture([...baseSessions(), alreadyOpen], {}, {
      discovery: {
        tmuxPath: '/home/dev/.local/bin/tmux', tmuxVersion: [3, 7],
        sessions: [
          { socketName: 'default', name: 'existing', windows: 2, attached: 1, created: 30 },
          { socketName: 'dtcc3-7-work', name: 'work', windows: 3, attached: 1, created: 20 },
          { socketName: 'default', name: 'notes', windows: 1, attached: 0, created: 10 },
        ],
      },
      createSessionResult: { id: 'imported-work', session: 'work', mode: 'control',
        tmuxPath: '/home/dev/.local/bin/tmux', tmuxVersion: [3, 7], socketName: 'dtcc3-7-work' },
    });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'dev@example.test'`);
    await $('#f-import-mode').click();
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(
      `document.querySelectorAll('#tmux-discovery .discovered-session').length === 2`));

    const discovered = await js(`Array.from(document.querySelectorAll(
      '#tmux-discovery .discovered-session')).map((node) => node.querySelector('.session-name').textContent + ' ' + node.querySelector('.session-meta').title)`);
    check(discovered.length === 2 && !discovered.some((text: string) => text.includes('existing'))
      && discovered[0].includes('work') && discovered[0].includes('3 windows')
      && discovered[0].includes('1 attached'),
    `TC-NS7 discovery skips already-open sessions and shows the remaining topology (got ${JSON.stringify(discovered)})`);

    await js(`document.querySelector('#tmux-discovery .discovered-session').click()`);
    check(await js(`document.getElementById('f-ok').getAttribute('aria-label')`) === 'Import session',
      'TC-NS7 selecting an existing session changes the primary action to Import');
    await submitCreate();
    await browser.waitUntil(async () => js(
      `!!document.querySelector('#sessions .session[data-id="imported-work"]')`));

    const discovers = await commandCalls('discover_tmux_sessions');
    const creates = await newSessionCalls();
    const sent = creates[0]?.[1]?.meta;
    check(discovers.length === 1 && discovers[0]?.[1]?.kind === 'remote'
      && discovers[0]?.[1]?.host === 'dev@example.test',
    `TC-NS7 discovery targets the selected SSH host (got ${JSON.stringify(discovers)})`);
    check(sent?.session === 'work' && sent?.socketName === 'dtcc3-7-work'
      && sent?.tmuxPath === '/home/dev/.local/bin/tmux'
      && JSON.stringify(sent?.tmuxVersion) === JSON.stringify([3, 7]),
    `TC-NS7 import preserves the discovered cross-client socket and probed tmux (got ${JSON.stringify(sent)})`);
    finish();
  });

  it('shows Maestri names as text and imports the original tmux identity', async () => {
    const { check, finish } = createChecks();
    const rawName = 'maestri-aaaaaaaa111122223333bbbbbbbbbbbb';
    const title = 'Project / Jira / <img onerror="bad"> orch';
    await loadFixture(baseSessions(), {}, {
      discovery: {
        tmuxPath: '/usr/bin/tmux', tmuxVersion: [3, 7],
        sessions: [{ socketName: 'default', name: rawName, title,
          windows: 1, attached: 1, created: 42 }],
      },
      createSessionResult: { id: 'maestri-import', session: rawName, mode: 'control',
        tmuxPath: '/usr/bin/tmux', tmuxVersion: [3, 7], socketName: 'default' },
    });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'dev@example.test'`);
    await $('#f-import-mode').click();
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(
      `document.querySelectorAll('#tmux-discovery .discovered-session').length === 1`));
    const display = await js(`(() => {
      const name = document.querySelector('#tmux-discovery .session-name');
      return { text: name.textContent, tooltip: name.title, children: name.children.length };
    })()`);
    check(display.text === title && display.tooltip === rawName && display.children === 0,
      `Maestri label is literal text with its real identity in a tooltip (got ${JSON.stringify(display)})`);
    await js(`document.querySelector('#tmux-discovery .discovered-session').click()`);
    check(await js(`document.getElementById('f-title').value`) === title,
      'friendly title is the default import title');
    await submitCreate();
    await browser.waitUntil(async () => (await newSessionCalls()).length === 1);
    const sent = (await newSessionCalls())[0]?.[1]?.meta;
    check(sent?.session === rawName && sent?.socketName === 'default' && sent?.title === title,
      `import retains the Maestri tmux name/socket while using the friendly title (got ${JSON.stringify(sent)})`);
    finish();
  });

  it('imports a closed shared session with its remote recovery recipe', async () => {
    const { check, finish } = createChecks();
    const recoveryTabs = [
      { window: '@1', title: 'editor', cwd: '/srv/project', shell: '/bin/zsh', lastCommand: 'codex' },
      { window: '@2', title: 'logs', cwd: '/srv/project', shell: '/bin/zsh', lastCommand: 'tail -f app.log' },
    ];
    await loadFixture(baseSessions(), {}, {
      discovery: {
        tmuxPath: '/usr/bin/tmux', tmuxVersion: [3, 7],
        sessions: [{
          socketName: 'dtcc3-7-closed', name: 'closed', title: 'Shared deploy',
          windows: 2, attached: 0, created: 42, state: 'closed', recoveryTabs,
        }],
      },
      createSessionResult: {
        id: 'restored-shared', session: 'closed', mode: 'control', tmuxPath: '/usr/bin/tmux',
        tmuxVersion: [3, 7], socketName: 'dtcc3-7-closed', ready: true,
      },
    });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'dev@example.test'`);
    await $('#f-import-mode').click();
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(
      `document.querySelectorAll('#tmux-discovery .discovered-session').length === 1`));

    const option = await js(`({
      name: document.querySelector('#tmux-discovery .session-name').textContent,
      detail: document.querySelector('#tmux-discovery .session-meta').title,
    })`);
    check(option.name === 'Shared deploy' && option.detail.includes('restore when imported'),
      `TC-NS7b closed registry entry is presented as recovery, not a live client (got ${JSON.stringify(option)})`);
    await js(`document.querySelector('#tmux-discovery .discovered-session').click()`);
    await submitCreate();
    await browser.waitUntil(async () => (await newSessionCalls()).length === 1);
    const sent = (await newSessionCalls())[0]?.[1]?.meta as undefined | {
      session?: string;
      socketName?: string;
      restorePending?: boolean;
      recoveryTabs?: Array<{ window?: string; cwd?: string; lastCommand?: string }>;
    };
    check(sent?.session === 'closed' && sent?.socketName === 'dtcc3-7-closed'
      && sent?.restorePending === true
      && sent?.recoveryTabs?.length === 2
      && sent.recoveryTabs[0]?.window === '@1' && sent.recoveryTabs[0]?.cwd === '/srv/project'
      && sent.recoveryTabs[0]?.lastCommand === 'codex'
      && sent.recoveryTabs[1]?.window === '@2' && sent.recoveryTabs[1]?.lastCommand === 'tail -f app.log',
    `TC-NS7b closed import forwards the shared recovery recipe (got ${JSON.stringify(sent)})`);
    finish();
  });

  it('shows an empty import state when every discovered session is already open', async () => {
    const { check, finish } = createChecks();
    const openSession = (n: number, name: string) => ({
      ...session(n, name),
      host: 'dev@example.test',
      session: name,
      socketName: 'default',
    });
    await loadFixture([
      ...baseSessions(),
      openSession(3, 'work'),
      openSession(4, 'notes'),
    ], {}, {
      discovery: {
        tmuxPath: '/usr/bin/tmux', tmuxVersion: [3, 6],
        sessions: [
          { socketName: 'default', name: 'work', windows: 3, attached: 1, created: 20 },
          { socketName: 'default', name: 'notes', windows: 1, attached: 0, created: 10 },
        ],
      },
    });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'dev@example.test'`);
    await $('#f-import-mode').click();
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(
      `document.getElementById('tmux-discovery').textContent.includes('already open')`));

    const state = await js(`({
      options: document.querySelectorAll('#tmux-discovery .discovered-session').length,
      message: document.getElementById('tmux-discovery').textContent,
      action: document.getElementById('f-ok').getAttribute('aria-label'),
    })`);
    check(state.options === 0
      && state.message === 'No new sessions to import. All discovered sessions are already open.'
      && state.action === 'Select a session to import',
    `TC-NS8 all-open discovery has no import choices (got ${JSON.stringify(state)})`);
    finish();
  });

  it('browses long session lists and preserves selections across filtering', async () => {
    // Synthetic labels only: do not use real workspace, floor, or terminal names here.
    const { check, finish } = createChecks();
    await browser.setWindowSize(1000, 900);
    await loadFixture(baseSessions(), {}, {
      discovery: { tmuxPath: '/usr/bin/tmux', sessions: Array.from({ length: 63 }, (_, i) => ({
        socketName: 'default', name: `maestri-${i}`, windows: 1, attached: 1, created: i,
        title: `Demo Workspace Alpha / ${i < 3 ? 'Demo Planning' : 'Demo Engineering'} / demo_long_terminal_name_${i}`,
      })) },
    });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'dev@example.test'`);
    await $('#f-import-mode').click();
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(`document.querySelectorAll('.discovered-session').length === 63`));
    const layout = await js(`({
      width: document.getElementById('dialog').getBoundingClientRect().width,
      height: document.getElementById('tmux-discovery').clientHeight,
      wraps: getComputedStyle(document.querySelector('.discovered-session .session-name')).whiteSpace,
      multi: document.getElementById('tmux-discovery').getAttribute('aria-multiselectable'),
    })`);
    check(layout.width >= 800 && layout.height >= 300 && layout.wraps === 'normal' && layout.multi === 'true',
      `large discovery browser wraps names and allows multi-selection (got ${JSON.stringify(layout)})`);
    await js(`(() => {
      document.querySelector('.discovered-session').click();
      const search = document.getElementById('f-session-search');
      search.value = 'demo planning'; search.dispatchEvent(new Event('input', { bubbles: true }));
      document.getElementById('f-select-all').click();
    })()`);
    const filtered = await js(`({
      visible: Array.from(document.querySelectorAll('.discovered-session')).filter(el => getComputedStyle(el).display !== 'none').length,
      selected: document.querySelectorAll('.discovered-session[aria-selected="true"]').length,
      count: document.getElementById('discovery-count').textContent,
      titleDisabled: document.getElementById('f-title').disabled,
      action: document.getElementById('f-ok').textContent,
    })`);
    check(filtered.visible === 3 && filtered.selected === 3 && filtered.count.includes('3 of 63')
      && filtered.titleDisabled && filtered.action.includes('Import 3 sessions'),
    `Select matches chooses only matching sessions and reports totals (got ${JSON.stringify(filtered)})`);
    await js(`(() => {
      const search = document.getElementById('f-session-search');
      search.value = 'maestri-62'; search.dispatchEvent(new Event('input', { bubbles: true }));
      document.querySelector('.discovered-session:not([hidden])').click();
    })()`);
    check(await js(`document.querySelectorAll('.discovered-session.selected').length`) === 4,
      'raw-ID filtering preserves earlier selections');
    await js(`(() => {
      const search = document.getElementById('f-session-search');
      search.value = ''; search.dispatchEvent(new Event('input', { bubbles: true }));
      document.getElementById('f-select-all').click();
    })()`);
    check(await js(`document.querySelectorAll('.discovered-session.selected').length`) === 63,
      'Select all selects all 63 sessions');
    await screenshotIfRequested(null, 'BUOY_IMPORT_SCREENSHOT');
    await js(`document.getElementById('f-clear-selection').click()`);
    check(await js(`document.querySelectorAll('.discovered-session.selected').length`) === 0,
      'Clear selection clears the complete selection');
    await browser.setWindowSize(520, 760);
    check(await js(`document.getElementById('dialog').getBoundingClientRect().width <= innerWidth`),
      'import dialog fits a narrow viewport');
    await js(`document.querySelector('.discovered-session').click()`);
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(`!document.getElementById('f-discover').disabled`));
    check(await js(`document.querySelectorAll('.discovered-session.selected').length`) === 0,
      'refresh clears stale selection');
    await js(`document.getElementById('f-local').click()`);
    check(await js(`document.getElementById('discovery-tools').hidden && !document.querySelector('.discovered-session')`),
      'changing host kind clears discovery controls');
    check((await newSessionCalls()).length === 0, 'browsing and selection never import sessions');
    finish();
  });

  it('imports multiple identities once with individual names and recovery metadata', async () => {
    const { check, finish } = createChecks();
    await loadFixture(baseSessions(), {}, {
      delay: { create_session: 100 },
      discovery: { tmuxPath: '/custom/tmux', tmuxVersion: [3, 7], sessions: [
        { socketName: 'default', name: 'work', title: 'Project / Ground / Editor', windows: 1, attached: 1, created: 11 },
        { socketName: 'other', name: 'work', title: 'Project / Jira / Review', windows: 1, attached: 0, created: 12 },
        { socketName: 'saved', name: 'closed', title: 'Saved shell', windows: 1, attached: 0, created: 13,
          state: 'closed', recoveryTabs: [{ window: '@1', title: 'shell', cwd: '/work' }] },
      ] },
    });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'dev@example.test'`);
    await $('#f-import-mode').click();
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(`document.querySelectorAll('.discovered-session').length === 3`));
    await js(`(() => {
      document.querySelector('.discovered-session').click();
      const title = document.getElementById('f-title'); title.value = 'My editor';
      title.dispatchEvent(new Event('input', { bubbles: true }));
      document.getElementById('f-select-all').click();
      document.getElementById('f-ok').click();
      document.getElementById('form').dispatchEvent(new SubmitEvent('submit', {
        submitter: document.getElementById('f-ok'), cancelable: true,
      }));
    })()`);
    check(await js(`document.getElementById('f-host').disabled && document.getElementById('f-import-mode').disabled`),
      'batch locks form changes while imports are running');
    await browser.waitUntil(async () => js(`!document.getElementById('dialog').open`));
    const calls = await newSessionCalls();
    const metas = calls.map(call => call[1]?.meta);
    check(calls.length === 3 && metas[0]?.title === 'My editor'
      && metas[1]?.title === 'Project / Jira / Review' && metas[2]?.title === 'Saved shell',
    `batch keeps individual names and single-selection overrides (got ${JSON.stringify(metas)})`);
    check(metas[0]?.session === 'work' && metas[1]?.session === 'work'
      && metas[0]?.socketName === 'default' && metas[1]?.socketName === 'other',
    'sessions with identical names on different sockets remain distinct');
    check(metas.every(meta => meta?.tmuxPath === '/custom/tmux' && JSON.stringify(meta?.tmuxVersion) === '[3,7]')
      && metas[2]?.restorePending === true && Array.isArray(metas[2]?.recoveryTabs),
    'every import retains discovery and per-session recovery metadata');
    check(await js(`document.querySelectorAll('#sessions .session').length`) === 5,
      'all successful imports appear in the sidebar');
    check(await js(`window.__setLastActive.filter(id => id.startsWith('created-')).length`) === 1,
      'batch activates only the final imported session');
    finish();
  });

  it('retains only unfinished imports after a partial failure and retries without duplicates', async () => {
    const { check, finish } = createChecks();
    await loadFixture(baseSessions(), {}, {
      rejectCreateSessions: { notes: 'fixture import denied' },
      discovery: { tmuxPath: '/usr/bin/tmux', sessions: ['work', 'notes', 'logs'].map(name => ({
        socketName: 'default', name, title: `Project / ${name}`, windows: 1, attached: 0, created: 10,
      })) },
    });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'dev@example.test'`);
    await $('#f-import-mode').click();
    await $('#f-discover').click();
    await browser.waitUntil(async () => js(`document.querySelectorAll('.discovered-session').length === 3`));
    await $('#f-select-all').click();
    await submitCreate();
    await browser.waitUntil(async () => js(`document.getElementById('f-err').textContent.includes('fixture import denied')`));
    const partial = await js(`({
      rows: document.querySelectorAll('#sessions .session').length,
      selected: document.querySelectorAll('.discovered-session.selected').length,
      message: document.getElementById('f-err').textContent,
      open: document.getElementById('dialog').open,
      unlocked: !document.getElementById('f-ok').disabled,
    })`);
    check(partial.rows === 3 && partial.selected === 2 && partial.open && partial.unlocked
      && partial.message.includes('Imported 1 of 3'), `partial success is retryable (got ${JSON.stringify(partial)})`);
    check((await newSessionCalls()).length === 2, 'batch stops on the first failure');
    await js(`delete window.__BUOY_UI_TEST__.fixture.backend.rejectCreateSessions.notes`);
    await submitCreate();
    await browser.waitUntil(async () => js(`!document.getElementById('dialog').open`));
    const calls = await newSessionCalls();
    check(calls.length === 4 && calls.filter(call => call[1]?.meta?.session === 'work').length === 1,
      'retry imports only unfinished sessions, never repeating a success');
    check(await js(`document.querySelectorAll('#sessions .session').length`) === 5,
      'retry preserves prior successes and adds the remaining sessions');
    check(await js(`window.__errs.length`) === 0, 'partial failures produce no unhandled renderer errors');
    finish();
  });

  it('keeps a backend creation failure visible and allows retry', async () => {
    const { check, finish } = createChecks();
    await loadFixture(baseSessions(), {}, { reject: { create_session: 'ssh spawn denied' } });
    await openDialog();
    await js(`document.getElementById('f-host').value = 'broken@example.test'`);
    await submitCreate();
    await browser.waitUntil(async () => js(
      `document.getElementById('f-err').textContent.includes('ssh spawn denied')`));

    let state = await js(`({
      open: document.getElementById('dialog').open,
      message: document.getElementById('f-err').textContent,
      rows: document.querySelectorAll('#sessions .session').length,
      rendererErrors: window.__errs.slice(),
    })`);
    check(state.open && state.rows === 2,
      `TC-NS9 failed creation stays open and adds no row (got ${JSON.stringify(state)})`);
    check(state.message === 'Could not create session: ssh spawn denied',
      `TC-NS9 failed creation shows the backend reason (got ${JSON.stringify(state.message)})`);
    check(state.rendererErrors.length === 0,
      `TC-NS9 the handled rejection produces no uncaught renderer error (got ${JSON.stringify(state.rendererErrors)})`);

    await js(`delete window.__BUOY_UI_TEST__.fixture.backend.reject.create_session`);
    await submitCreate();
    await browser.waitUntil(async () => js(
      `!!document.querySelector('#sessions .session[data-id="created-1"]')`));
    state = await js(`({
      open: document.getElementById('dialog').open,
      rows: document.querySelectorAll('#sessions .session').length,
      active: document.querySelector('#sessions .session.active').dataset.id,
    })`);
    check(!state.open && state.rows === 3 && state.active === 'created-1',
      `TC-NS9 retry succeeds without reopening the dialog (got ${JSON.stringify(state)})`);
    check((await newSessionCalls()).length === 2,
      'TC-NS9 one failed attempt plus one retry produced exactly two backend calls');
    finish();
  });
});
