import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  buildSidebarTree, readSidebarPreferences, reorderSidebarSiblings, saveSidebarPreferences,
  sidebarPath, sidebarStorageKey, sidebarWidthBounds,
} from '../apps/desktop/ui/src/sidebar.js';

test('groups every spaced prefix while preserving first-seen order and full identities', () => {
  const tree = buildSidebarTree([
    { id: '1', title: 'Demo Workspace Alpha / Demo Planning / demo_review' },
    { id: '2', title: 'Plain shell' },
    { id: '3', title: 'Demo Workspace Alpha / Demo Engineering / demo_editor' },
    { id: '4', title: 'Demo Workspace Alpha / Demo Planning / demo_review' },
    { id: '5', title: 'Demo Workspace Alpha / Demo Planning / Demo Nested / demo_logs' },
  ]);
  const root = tree[0]!;
  assert.equal(root.kind, 'group');
  if (root.kind !== 'group') return;
  assert.equal(root.label, 'Demo Workspace Alpha');
  assert.deepEqual(root.ids, ['1', '3', '4', '5']);
  assert.deepEqual(tree[1], { kind: 'session', id: '2', label: 'Plain shell' });
  const jira = root.children[0]!;
  assert.equal(jira.kind, 'group');
  if (jira.kind !== 'group') return;
  assert.deepEqual(jira.children.slice(0, 2), [
    { kind: 'session', id: '1', label: 'demo_review' }, { kind: 'session', id: '4', label: 'demo_review' },
  ]);
  assert.deepEqual(jira.ids, ['1', '4', '5']);
  assert.equal(jira.children[2]?.kind, 'group');
});

test('keeps filesystem names and malformed paths flat and treats hostile names literally', () => {
  for (const title of ['/srv/project', 'one /  / two', ' / two', 'one / ']) {
    assert.deepEqual(sidebarPath(title), [title]);
  }
  assert.deepEqual(buildSidebarTree([{ id: '<id>', title: '<img onerror="bad"> / __proto__ / leaf' }])[0], {
    kind: 'group', key: '["<img onerror=\\"bad\\">"]', path: ['<img onerror="bad">'],
    label: '<img onerror="bad">', ids: ['<id>'], children: [{
      kind: 'group', key: '["<img onerror=\\"bad\\">","__proto__"]',
      path: ['<img onerror="bad">', '__proto__'], label: '__proto__', ids: ['<id>'],
      children: [{ kind: 'session', id: '<id>', label: 'leaf' }],
    }],
  });
  assert.equal(sidebarPath(Array(70).fill('segment').join(' / ')).length, 1);
});

test('prefix keys distinguish repeated names at separate depths and workspaces', () => {
  const tree = buildSidebarTree([
    { id: '1', title: 'A / Ground / editor' },
    { id: '2', title: 'B / Ground / editor' },
    { id: '3', title: 'A / A / editor' },
  ]);
  assert.equal(tree.length, 2);
  const keys: string[] = [];
  const visit = (nodes: typeof tree) => nodes.forEach(node => {
    if (node.kind === 'group') { keys.push(node.key); visit(node.children); }
  });
  visit(tree);
  assert.equal(new Set(keys).size, 5);
});

test('reordering siblings preserves all unrelated slots and never crosses prefixes', () => {
  const sessions = [
    { id: '1', title: 'A / Ground / first' }, { id: '2', title: 'B / Ground / other' },
    { id: '3', title: 'A / Ground / second' }, { id: '4', title: 'A / Jira / other' },
  ];
  assert.deepEqual(reorderSidebarSiblings(sessions, '1', '3'), ['3', '2', '1', '4']);
  assert.deepEqual(reorderSidebarSiblings(sessions, '3', '1'), ['3', '2', '1', '4']);
  assert.deepEqual(reorderSidebarSiblings(sessions, '1', '4'), ['1', '2', '3', '4']);
  assert.deepEqual(reorderSidebarSiblings(sessions, 'missing', '3'), ['1', '2', '3', '4']);
});

test('sidebar preferences round-trip without native session metadata', () => {
  const values = new Map<string, string>();
  const storage = { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { values.set(key, value); } };
  const prefs = { width: 380, collapsed: new Set(['["Demo Workspace Alpha"]', '["Demo Workspace Alpha","Demo Engineering"]']) };
  saveSidebarPreferences(prefs, storage);
  assert.deepEqual(readSidebarPreferences(storage), prefs);
  assert.deepEqual(Object.keys(JSON.parse(values.get(sidebarStorageKey)!)), ['width', 'collapsed']);
});

test('malformed, oversized and unavailable layout storage degrades safely', () => {
  for (const raw of ['{bad', 'null', '[]', 'x'.repeat(131073), '{"width":900,"collapsed":[2,"bad","[]"]}']) {
    assert.deepEqual(readSidebarPreferences({ getItem: () => raw, setItem() {} }),
      { width: null, collapsed: new Set() });
  }
  const blocked = { getItem(): string { throw new Error('blocked'); }, setItem() { throw new Error('blocked'); } };
  assert.deepEqual(readSidebarPreferences(blocked), { width: null, collapsed: new Set() });
  assert.doesNotThrow(() => saveSidebarPreferences({ width: null, collapsed: new Set() }, blocked));
  assert.deepEqual(readSidebarPreferences(), { width: null, collapsed: new Set() });
});

test('sidebar width bounds reserve terminal space and limit excessive widths', () => {
  assert.deepEqual(sidebarWidthBounds(1100), { min: 160, max: 640 });
  assert.deepEqual(sidebarWidthBounds(600), { min: 160, max: 360 });
  assert.deepEqual(sidebarWidthBounds(300), { min: 140, max: 180 });
});
