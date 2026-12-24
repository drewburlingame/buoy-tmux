// Pure helpers for "Load a server" / "Refresh servers": the remembered server list, duplicate
// detection and applying a backend SyncReport to the renderer's session rows. No DOM here.
import type { SessionMeta, SessionState, SessionTransport, SyncReport } from './types.js';

export const serversStorageKey = 'buoy.servers.v1';
export interface LoadedServer { kind: SessionTransport; host: string }
type ServerStorage = Pick<Storage, 'getItem' | 'setItem'>;

function cleanServer(value: unknown): LoadedServer | null {
  if (!value || typeof value !== 'object') return null;
  const { kind, host } = value as { kind?: unknown; host?: unknown };
  if (kind === 'local') return { kind, host: '' };
  if (kind === 'ssh' && typeof host === 'string' && host.trim()) return { kind, host: host.trim() };
  return null;
}

export function addServerTo(list: LoadedServer[], server: LoadedServer): LoadedServer[] {
  const clean = cleanServer(server);
  if (!clean || list.some(item => item.kind === clean.kind && item.host === clean.host)) return list;
  return [...list, clean];
}

export function readServers(storage?: ServerStorage | null): LoadedServer[] {
  try {
    const parsed: unknown = JSON.parse(storage?.getItem(serversStorageKey) ?? '[]');
    if (!Array.isArray(parsed)) return [];
    return parsed.reduce<LoadedServer[]>((list, item) => {
      const clean = cleanServer(item);
      return clean ? addServerTo(list, clean) : list;
    }, []);
  } catch { return []; }
}

export function rememberServer(storage: ServerStorage | null | undefined, server: LoadedServer): LoadedServer[] {
  const current = readServers(storage);
  const next = addServerTo(current, server);
  if (next !== current) {
    try { storage?.setItem(serversStorageKey, JSON.stringify(next)); } catch { /* keep working unsaved */ }
  }
  return next;
}

/** Does a view already hold this tmux session on this server? (A sync snapshot can race imports.) */
export function alreadyImported(
  metas: Iterable<SessionMeta>, server: LoadedServer, add: { socketName: string; name: string },
): boolean {
  for (const meta of metas) {
    // Rust ignores archived rows too: a re-created session is new. A missing row's session is gone.
    if (meta.archived || meta.missing) continue;
    if (meta.session === add.name && meta.socketName === add.socketName
        && meta.transport === server.kind && meta.host === server.host) return true;
  }
  return false;
}

export interface SyncTotals {
  added: number; renamed: number; missing: number; restored: number; orphaned: number; failed: number;
  /** Sessions whose names Buoy cannot import. */
  skippedNames: number;
  /** Sockets of other tmux servers that discovery does not scan. */
  skippedSockets: number;
  /** Some server's Maestri listing was incomplete, so its "not in Maestri" marks were skipped. */
  maestriIncomplete: boolean;
}
export const emptyTotals = (): SyncTotals => (
  { added: 0, renamed: 0, missing: 0, restored: 0, orphaned: 0, failed: 0, skippedNames: 0, skippedSockets: 0, maestriIncomplete: false });

/** Add one server's import outcome to the refresh totals. */
export function addImportResult(totals: SyncTotals, result: { imported: number; orphaned: number; errors: unknown[] }): void {
  totals.added += result.imported; totals.orphaned += result.orphaned; totals.failed += result.errors.length;
}

export function summarizeSync(t: SyncTotals): string {
  return `Servers: ${t.added} added, ${t.renamed} renamed/moved, ${t.missing} missing, ${t.restored} back, ${t.orphaned} not in Maestri`
    + (t.failed ? `, ${t.failed} failed` : '')
    + (t.skippedNames ? `, ${t.skippedNames} skipped: unsupported names` : '')
    + (t.skippedSockets ? `, ${t.skippedSockets} other tmux servers not scanned` : '')
    + (t.maestriIncomplete ? '; Maestri list incomplete, not-in-Maestri marks skipped' : '');
}

/** A row the sync marked missing must not be attached, unless it is waiting for a deliberate
 *  restore (closed, then resumed from History): that recreate is exactly what it is for. */
export function blocksAttach(meta: Pick<SessionMeta, 'missing' | 'restorePending'>): boolean {
  return !!meta.missing && !meta.restorePending;
}

/** The part of a renderer View that a sync report touches. */
export interface RowRef {
  meta: SessionMeta; renaming?: unknown; started?: boolean; state?: SessionState; inputReady?: boolean;
}
export interface RowSnapshot {
  row: RowRef; host: string; session: string; transport: string; socketName: string | undefined;
  created: number | undefined; title: string | undefined; archived: boolean | undefined; detached: boolean | undefined;
}

export function snapshotRows(rows: Map<string, RowRef>): Map<string, RowSnapshot> {
  return new Map([...rows].map(([id, row]) => [id, {
    row, host: row.meta.host, session: row.meta.session, transport: row.meta.transport,
    socketName: row.meta.socketName, created: row.meta.tmuxCreatedAt, title: row.meta.title,
    archived: row.meta.archived, detached: row.meta.detached,
  }]));
}

/** Apply a report to live rows. Retitles use the same guards as the Maestri metadata refresh:
 *  a row that changed or is being renamed since the snapshot is left alone. Returns counts of
 *  what was actually applied. */
export function applySyncReport(
  report: SyncReport, rows: Map<string, RowRef>, snapshot: Map<string, RowSnapshot>,
): { renamed: number; missing: number; restored: number; orphaned: number } {
  let renamed = 0, missing = 0, restored = 0, orphaned = 0;
  for (const patch of report.retitled) {
    const old = snapshot.get(patch.id), row = rows.get(patch.id);
    if (!old || !row || row !== old.row || row.renaming || row.meta.host !== old.host
        || row.meta.session !== old.session || row.meta.transport !== old.transport
        || row.meta.socketName !== old.socketName || row.meta.tmuxCreatedAt !== old.created
        || row.meta.title !== old.title || (row.meta.title ?? null) !== patch.previousTitle
        || row.meta.archived !== old.archived || row.meta.detached !== old.detached) continue;
    row.meta.title = patch.title;
    renamed++;
  }
  for (const id of report.missing) {
    const row = rows.get(id);
    if (row) { row.meta.missing = true; missing++; }
  }
  for (const id of report.stopped) {
    const row = rows.get(id);
    // Rust took this row's backend out (the app's normal "backend ended" state): a later restore
    // must be able to connect again instead of finding `started` still set.
    if (row) { row.started = false; row.state = 'idle'; row.inputReady = false; }
  }
  for (const id of report.restored) {
    const row = rows.get(id);
    if (row) { delete row.meta.missing; restored++; }
  }
  for (const id of report.orphaned) {
    const row = rows.get(id);
    if (row) { row.meta.maestriOrphan = true; orphaned++; }
  }
  return { renamed, missing, restored, orphaned };
}

/** The report only says what became orphaned/missing or retitled; mirror the saved flags so a
 *  cleared flag disappears too, and the saved title (the report's patch is skipped while a rename
 *  editor is open, and a later refresh would not repeat it). A row being renamed keeps its title. */
export function mirrorSyncFlags(rows: Map<string, RowRef>, saved: SessionMeta[]): void {
  for (const meta of saved) {
    const row = rows.get(meta.id);
    if (!row || row.meta.session !== meta.session || row.meta.host !== meta.host) continue;
    if (meta.missing) row.meta.missing = true; else delete row.meta.missing;
    if (meta.maestriOrphan) row.meta.maestriOrphan = true; else delete row.meta.maestriOrphan;
    if (!row.renaming && meta.title) row.meta.title = meta.title;
    if (meta.tmuxCreatedAt) row.meta.tmuxCreatedAt = meta.tmuxCreatedAt;
  }
}

/** One in-flight sync+import operation at a time: Refresh servers and Load all both use it. */
export function createExclusive() {
  let busy = false;
  return {
    async run<T>(fn: () => Promise<T>): Promise<{ ran: true; value: T } | { ran: false }> {
      if (busy) return { ran: false };
      busy = true;
      try { return { ran: true, value: await fn() }; } finally { busy = false; }
    },
  };
}
