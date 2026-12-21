import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  executeAutomation, inspectDiscovery, installAutomation,
} from '../apps/desktop/ui/src/automation.js';
import type { AutomationRequest } from '../apps/desktop/ui/src/automation.js';

function fixture() {
  const clicks: string[] = [];
  const nodes: Record<string, any> = {};
  const control = (id: string, properties: Record<string, unknown> = {}) => {
    const node: any = {
      textContent: '', title: '', value: '', disabled: false, open: false,
      attrs: {}, rows: [],
      getAttribute(name: string) { return this.attrs[name] ?? null; },
      querySelectorAll() { return this.rows; },
      click() { clicks.push(id); },
      dispatchEvent() { return true; },
      ...properties,
    };
    nodes[id] = node;
    return node;
  };
  const dialog = control('dialog');
  const mode = control('f-import-mode', { attrs: { 'aria-pressed': 'false' } });
  const kind = control('f-kind', { value: 'remote' });
  control('f-host');
  control('f-err');
  control('f-discover', { click() { clicks.push('f-discover'); this.disabled = true; } });
  control('tmux-discovery');
  nodes['empty-import'] = {
    click() { clicks.push('empty-import'); dialog.open = true; mode.attrs['aria-pressed'] = 'true'; },
  };
  mode.click = () => { clicks.push('f-import-mode'); mode.attrs['aria-pressed'] = 'true'; };
  for (const value of ['local', 'remote']) control('f-' + value, {
    click() { clicks.push('f-' + value); kind.value = value; },
  });
  control('f-ok', { click() { throw new Error('Must never submit or import'); } });
  const doc = {
    getElementById(id: string) {
      assert.notEqual(id, 'f-ssh-password', 'password fields must not be read');
      assert.notEqual(id, 'term', 'terminal output must not be read');
      return nodes[id];
    },
    querySelectorAll(selector: string) {
      assert.equal(selector, '#sessions .session');
      return [];
    },
    defaultView: null,
  } as unknown as Document;
  return { doc, nodes, clicks };
}

test('automation inspects only rendered discovery fields and preserves literal labels', () => {
  const { doc, nodes } = fixture();
  nodes['tmux-discovery'].rows = [{
    querySelector(selector: string) {
      if (selector === '.session-name') {
        return { textContent: '<img> orch', title: 'maestri-abc' };
      }
      assert.equal(selector, '.session-meta');
      return { title: '1 window' };
    },
  }];
  const snapshot = inspectDiscovery(doc);
  assert.deepEqual(snapshot.sessions, [
    { label: '<img> orch', tmuxName: 'maestri-abc', detail: '1 window' },
  ]);
  assert.deepEqual(Object.keys(snapshot).sort(), [
    'busy', 'dialogOpen', 'error', 'host', 'importMode', 'kind', 'message',
    'rowsTruncated', 'sessions', 'workspaceCount',
  ].sort());
});

test('automation can open import, select kind, fill host, and trigger real controls only', () => {
  const { doc, nodes, clicks } = fixture();
  executeAutomation(doc, { command: 'open_import' });
  executeAutomation(doc, { command: 'set_kind', kind: 'local' });
  executeAutomation(doc, { command: 'set_host', host: 'dev@example.test' });
  const result = executeAutomation(doc, { command: 'discover' });
  assert.equal(result.dialogOpen, true);
  assert.equal(result.kind, 'local');
  assert.equal(result.host, 'dev@example.test');
  assert.equal(result.busy, true);
  assert.deepEqual(clicks, ['empty-import', 'f-local', 'f-discover']);
  assert.equal(nodes['f-ok'].disabled, false);
  assert.throws(() => executeAutomation(doc, { command: 'discover' }), /already running/);
});

test('session-changing commands and wrong-dialog actions are refused', () => {
  const { doc, clicks } = fixture();
  for (const command of ['import', 'input', 'close', 'kill', 'eval', 'click']) {
    assert.throws(() => executeAutomation(doc, { command } as unknown as AutomationRequest),
      /Unsupported/);
  }
  assert.throws(() => executeAutomation(doc, { command: 'discover' }), /import dialog/);
  assert.deepEqual(clicks, []);
});

test('inspection bounds text and discovery rows without splitting Unicode characters', () => {
  const { doc, nodes } = fixture();
  nodes['f-err'].textContent = '界'.repeat(2000);
  nodes['tmux-discovery'].rows = Array.from({ length: 300 }, () => ({
    querySelector() { return { textContent: '🙂'.repeat(800), title: 'x'.repeat(900) }; },
  }));
  const result = inspectDiscovery(doc);
  assert.equal(result.sessions.length, 256);
  assert.equal(result.rowsTruncated, true);
  assert.equal(Array.from(result.sessions[0]!.label).length, 512);
  assert.equal(Array.from(result.error).length, 1200);
});

test('disabled or fixture-only windows install no automation listeners or IPC calls', async () => {
  const fail = () => { throw new Error('Automation must remain inactive'); };
  const win = { __TAURI__: { event: { listen: fail }, core: { invoke: fail } } };
  assert.equal(await installAutomation(win as unknown as Window), false);
  assert.equal(await installAutomation({
    ...win, __BUOY_AUTOMATION_ENABLED__: true, __BUOY_UI_TEST__: {},
  } as unknown as Window), false);
});

test('enabled bridge registers before marking ready and routes structured replies', async () => {
  const { doc } = fixture();
  const calls: string[] = [];
  let receive: ((event: TauriEvent<any>) => void) | undefined;
  let reply: any;
  const win = {
    __BUOY_AUTOMATION_ENABLED__: true,
    document: doc,
    __TAURI__: {
      event: {
        async listen(name: string, callback: typeof receive) {
          assert.equal(name, 'buoy:automation-request');
          receive = callback; calls.push('listen'); return () => {};
        },
      },
      core: {
        async invoke(command: string, args: any) {
          calls.push(command);
          if (command === 'automation_reply') reply = args;
        },
      },
    },
  };
  assert.equal(await installAutomation(win as unknown as Window), true);
  assert.deepEqual(calls, ['listen', 'automation_ready']);
  receive!({ payload: { id: 1, request: { command: 'inspect' } } });
  assert.equal(reply.id, 1);
  assert.equal(reply.result.ok, true);
  assert.equal(reply.result.result.workspaceCount, 0);
});
