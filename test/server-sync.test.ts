import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  alreadyImported, applySyncReport, mirrorSyncFlags, readServers, rememberServer, serversStorageKey,
  snapshotRows, summarizeSync, createExclusive, emptyTotals, blocksAttach, addImportResult, type RowRef,
} from '../apps/desktop/ui/src/server-sync.js';
import type { SessionMeta, SyncReport } from '../apps/desktop/ui/src/types.js';

const memory = (initial?: string) => {
  const data = new Map<string, string>(initial === undefined ? [] : [[serversStorageKey, initial]]);
  return { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => { data.set(k, v); }, data };
};
const meta = (id: string, over: Partial<SessionMeta> = {}): SessionMeta => ({
  id, host: 'me@box', session: 's-' + id, transport: 'ssh', mode: 'control', title: 'W / F / ' + id,
  socketName: 'default', ...over,
});
const report = (over: Partial<SyncReport> = {}): SyncReport => ({
  kind: 'ssh', host: 'me@box', tmuxPath: '/usr/bin/tmux', tmuxVersion: [3, 6], added: [], retitled: [],
  missing: [], restored: [], orphaned: [], stopped: [], unchanged: 0, skipped: 0, maestriKnown: true, ...over,
});
const rowsOf = (...metas: SessionMeta[]) => new Map<string, RowRef>(metas.map(m => [m.id, { meta: m }]));

test('server list: empty, corrupt or throwing storage reads as empty and never throws', () => {
  assert.deepEqual(readServers(memory()), []);
  assert.deepEqual(readServers(null), []);
  assert.deepEqual(readServers(memory('not json')), []);
  assert.deepEqual(readServers(memory('{"kind":"ssh"}')), []);
  const boom = { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('denied'); } };
  assert.deepEqual(readServers(boom), []);
  assert.deepEqual(rememberServer(boom, { kind: 'ssh', host: 'a@b' }), [{ kind: 'ssh', host: 'a@b' }]);
});

test('server list: remembers, dedupes by kind+host, normalizes local and drops junk', () => {
  const store = memory();
  rememberServer(store, { kind: 'ssh', host: ' me@box ' });
  rememberServer(store, { kind: 'ssh', host: 'me@box' });
  rememberServer(store, { kind: 'local', host: 'ignored' });
  rememberServer(store, { kind: 'local', host: '' });
  rememberServer(store, { kind: 'ssh', host: '  ' });
  assert.deepEqual(readServers(store), [{ kind: 'ssh', host: 'me@box' }, { kind: 'local', host: '' }]);
  assert.deepEqual(readServers(memory('[{"kind":"x","host":"h"},{"kind":"ssh","host":"h"},{"kind":"ssh","host":"h"},7]')),
    [{ kind: 'ssh', host: 'h' }]);
});

test('alreadyImported matches socket, name, transport and host', () => {
  const rows = [meta('1')];
  const server = { kind: 'ssh' as const, host: 'me@box' };
  assert.equal(alreadyImported(rows, server, { socketName: 'default', name: 's-1' }), true);
  assert.equal(alreadyImported(rows, server, { socketName: 'other', name: 's-1' }), false);
  assert.equal(alreadyImported(rows, server, { socketName: 'default', name: 's-2' }), false);
  assert.equal(alreadyImported(rows, { kind: 'local', host: '' }, { socketName: 'default', name: 's-1' }), false);
});

test('applySyncReport retitles, marks missing, restores and orphans', () => {
  const rows = rowsOf(meta('1'), meta('2', { missing: true }), meta('3'), meta('4'));
  const snap = snapshotRows(rows);
  const result = applySyncReport(report({
    retitled: [{ id: '1', previousTitle: 'W / F / 1', title: 'W / G / 1' }],
    missing: ['3'], restored: ['2'], orphaned: ['4'],
  }), rows, snap);
  assert.deepEqual(result, { renamed: 1, missing: 1, restored: 1, orphaned: 1 });
  assert.equal(rows.get('1')!.meta.title, 'W / G / 1');
  assert.equal(rows.get('2')!.meta.missing, undefined);
  assert.equal(rows.get('3')!.meta.missing, true);
  assert.equal(rows.get('4')!.meta.maestriOrphan, true);
});

test('a row marked missing forgets its backend so a later restore can connect again', () => {
  const rows = new Map<string, RowRef>([
    ['1', { meta: meta('1'), started: true, state: 'connected', inputReady: true }],
    ['2', { meta: meta('2'), started: true, state: 'connected', inputReady: true }],
  ]);
  const snap = snapshotRows(rows);
  applySyncReport(report({ missing: ['1'], stopped: ['1'] }), rows, snap);
  const gone = rows.get('1')!;
  assert.equal(gone.started, false);
  assert.notEqual(gone.state, 'connected');
  assert.equal(gone.inputReady, false);
  // A row not reported missing keeps its live connection.
  assert.deepEqual([rows.get('2')!.started, rows.get('2')!.state], [true, 'connected']);
  // Restored again: the flag clears and nothing says it is still connected.
  applySyncReport(report({ restored: ['1'] }), rows, snapshotRows(rows));
  assert.equal(rows.get('1')!.meta.missing, undefined);
  assert.equal(blocksAttach(rows.get('1')!.meta), false);
  assert.equal(rows.get('1')!.started, false);
});

test('applySyncReport skips a retitle when the row changed or is being renamed', () => {
  const patch = { id: '1', previousTitle: 'W / F / 1', title: 'W / G / 1' };
  const renaming = rowsOf(meta('1'));
  const s1 = snapshotRows(renaming);
  renaming.get('1')!.renaming = true;
  assert.equal(applySyncReport(report({ retitled: [patch] }), renaming, s1).renamed, 0);
  const edited = rowsOf(meta('1'));
  const s2 = snapshotRows(edited);
  edited.get('1')!.meta.title = 'My own name';
  assert.equal(applySyncReport(report({ retitled: [patch] }), edited, s2).renamed, 0);
  assert.equal(edited.get('1')!.meta.title, 'My own name');
  const gone = rowsOf(meta('1'));
  const s3 = snapshotRows(gone);
  assert.equal(applySyncReport(report({ retitled: [patch] }), new Map(), s3).renamed, 0);
});

test('mirrorSyncFlags copies cleared flags and the saved title, but not onto a row being renamed', () => {
  const rows = rowsOf(meta('1', { maestriOrphan: true }), meta('2', { missing: true, title: 'mine' }),
    meta('3', { title: 'typing' }));
  rows.get('3')!.renaming = true;
  mirrorSyncFlags(rows, [meta('1'), meta('2', { missing: true, title: 'other' }), meta('3', { title: 'saved' }),
    meta('9', { maestriOrphan: true })]);
  assert.equal(rows.get('1')!.meta.maestriOrphan, undefined);
  assert.equal(rows.get('2')!.meta.missing, true);
  assert.equal(rows.get('2')!.meta.title, 'other');
  assert.equal(rows.get('3')!.meta.title, 'typing');
});

test('mirrorSyncFlags picks up a title the report skipped while the rename editor was open', () => {
  const rows = rowsOf(meta('1', { title: 'W / F / 1' }));
  rows.get('1')!.renaming = true;
  mirrorSyncFlags(rows, [meta('1', { title: 'W / G / 1' })]);
  assert.equal(rows.get('1')!.meta.title, 'W / F / 1');
  rows.get('1')!.renaming = false;
  mirrorSyncFlags(rows, [meta('1', { title: 'W / G / 1' })]);
  assert.equal(rows.get('1')!.meta.title, 'W / G / 1');
});

test('alreadyImported ignores archived rows, so a re-created session is added again', () => {
  const server = { kind: 'ssh' as const, host: 'me@box' };
  const add = { socketName: 'default', name: 's-1' };
  assert.equal(alreadyImported([meta('1', { archived: true })], server, add), false);
  assert.equal(alreadyImported([meta('1', { archived: true }), meta('1b', { session: 's-1' })], server, add), true);
});

test('alreadyImported ignores creation times: a same-named live row is the session', () => {
  const server = { kind: 'ssh' as const, host: 'me@box' };
  const add = { socketName: 'default', name: 'work', created: 200 };
  for (const over of [{ tmuxCreatedAt: 100 }, { tmuxCreatedAt: 200 }, {}]) {
    assert.equal(alreadyImported([meta('1', { session: 'work', ...over })], server, add), true);
  }
  assert.equal(alreadyImported([meta('1', { session: 'work', tmuxCreatedAt: 100, missing: true })], server, add), false);
});

test('mirrorSyncFlags follows the saved creation time so a reconnect never submits a stale one', () => {
  const rows = rowsOf(meta('1', { tmuxCreatedAt: 100 }), meta('2'));
  mirrorSyncFlags(rows, [meta('1', { tmuxCreatedAt: 200 }), meta('2', { tmuxCreatedAt: 300 })]);
  assert.equal(rows.get('1')!.meta.tmuxCreatedAt, 200);
  assert.equal(rows.get('2')!.meta.tmuxCreatedAt, 300);
  mirrorSyncFlags(rows, [meta('1')]);
  assert.equal(rows.get('1')!.meta.tmuxCreatedAt, 200, 'a saved row with no time does not erase it');
});

test('only rows whose backend Rust stopped forget their connection', () => {
  const rows = new Map<string, RowRef>([
    ['1', { meta: meta('1'), started: true, state: 'connected', inputReady: true }],
    ['2', { meta: meta('2'), started: true, state: 'connected', inputReady: true }],
  ]);
  const result = applySyncReport(report({ missing: ['1', '2'], stopped: ['1'] }), rows, snapshotRows(rows));
  assert.equal(result.missing, 2);
  assert.equal(rows.get('2')!.meta.missing, true);
  assert.deepEqual([rows.get('1')!.started, rows.get('1')!.state, rows.get('1')!.inputReady], [false, 'idle', false]);
  assert.deepEqual([rows.get('2')!.started, rows.get('2')!.state, rows.get('2')!.inputReady], [true, 'connected', true]);
});

test('imported not-in-Maestri sessions count toward the refresh totals', () => {
  const totals = emptyTotals();
  addImportResult(totals, { imported: 2, orphaned: 1, errors: ['x'] });
  assert.deepEqual([totals.added, totals.orphaned, totals.failed], [2, 1, 1]);
  assert.ok(summarizeSync(totals).includes('1 not in Maestri'));
});

test('only one sync operation runs at a time and the guard is released afterwards, even on failure', async () => {
  const guard = createExclusive();
  let release!: () => void;
  const first = guard.run(() => new Promise<string>(resolve => { release = () => resolve('done'); }));
  const second = await guard.run(async () => 'second');
  assert.deepEqual(second, { ran: false });
  release();
  assert.deepEqual(await first, { ran: true, value: 'done' });
  await assert.rejects(guard.run(async () => { throw new Error('boom'); }), /boom/);
  assert.deepEqual(await guard.run(async () => 'again'), { ran: true, value: 'again' });
});

test('summarizeSync words the totals and only mentions failures when there are some', () => {
  assert.equal(summarizeSync({ ...emptyTotals(), added: 2, renamed: 1, missing: 3, restored: 4, orphaned: 5 }),
    'Servers: 2 added, 1 renamed/moved, 3 missing, 4 back, 5 not in Maestri');
  assert.ok(summarizeSync({ ...emptyTotals(), failed: 1 }).endsWith(', 1 failed'));
});

test('summarizeSync counts names it could not import', () => {
  assert.ok(!summarizeSync(emptyTotals()).includes('skipped'));
  assert.equal(summarizeSync({ ...emptyTotals(), skippedNames: 3 }),
    'Servers: 0 added, 0 renamed/moved, 0 missing, 0 back, 0 not in Maestri, 3 skipped: unsupported names');
  assert.ok(summarizeSync({ ...emptyTotals(), failed: 1, skippedNames: 1, maestriIncomplete: true })
    .endsWith(', 1 failed, 1 skipped: unsupported names; Maestri list incomplete, not-in-Maestri marks skipped'));
});

test('summarizeSync counts other tmux servers it did not scan', () => {
  assert.ok(!summarizeSync(emptyTotals()).includes('not scanned'));
  assert.equal(summarizeSync({ ...emptyTotals(), skippedSockets: 2 }),
    'Servers: 0 added, 0 renamed/moved, 0 missing, 0 back, 0 not in Maestri, 2 other tmux servers not scanned');
  assert.ok(summarizeSync({ ...emptyTotals(), skippedSockets: 1, skippedNames: 1 })
    .endsWith(', 1 skipped: unsupported names, 1 other tmux servers not scanned'));
});

test('summarizeSync says when the Maestri listing was incomplete', () => {
  const plain = summarizeSync(emptyTotals());
  assert.ok(!plain.includes('incomplete'));
  assert.equal(summarizeSync({ ...emptyTotals(), maestriIncomplete: true }),
    plain + '; Maestri list incomplete, not-in-Maestri marks skipped');
  assert.ok(summarizeSync({ ...emptyTotals(), failed: 1, maestriIncomplete: true })
    .endsWith(', 1 failed; Maestri list incomplete, not-in-Maestri marks skipped'));
});

test('a missing row blocks attach unless it is waiting for a restore', () => {
  assert.equal(blocksAttach({}), false);
  assert.equal(blocksAttach({ missing: true }), true);
  assert.equal(blocksAttach({ missing: true, restorePending: false }), true);
  assert.equal(blocksAttach({ missing: true, restorePending: true }), false);
  assert.equal(blocksAttach({ restorePending: true }), false);
});
