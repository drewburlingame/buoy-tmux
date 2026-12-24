// Pure helpers for "Load a server" / "Refresh servers": the remembered server list, duplicate
// detection and applying a backend SyncReport to the renderer's session rows. No DOM here.
import type { SessionMeta, SessionTransport, SyncReport } from './types.js';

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
    if (meta.session === add.name && meta.socketName === add.socketName
        && meta.transport === server.kind && meta.host === server.host) return true;
  }
  return false;
}

export interface SyncTotals {
  added: number; renamed: number; missing: number; restored: number; orphaned: number; failed: number;
  /** Some server's Maestri listing was incomplete, so its "not in Maestri" marks were skipped. */
  maestriIncomplete: boolean;
}
export const emptyTotals = (): SyncTotals => (
  { added: 0, renamed: 0, missing: 0, restored: 0, orphaned: 0, failed: 0, maestriIncomplete: false });

export function summarizeSync(t: SyncTotals): string {
  return `Servers: ${t.added} added, ${t.renamed} renamed/moved, ${t.missing} missing, ${t.restored} back, ${t.orphaned} not in Maestri`
    + (t.failed ? `, ${t.failed} failed` : '')
    + (t.maestriIncomplete ? '; Maestri list incomplete, not-in-Maestri marks skipped' : '');
}

/** A row the sync marked missing must not be attached, unless it is waiting for a deliberate
 *  restore (closed, then resumed from History): that recreate is exactly what it is for. */
export function blocksAttach(meta: Pick<SessionMeta, 'missing' | 'restorePending'>): boolean {
  return !!meta.missing && !meta.restorePending;
}

export interface RowRef { meta: SessionMeta; renaming?: unknown }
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

/** The report only says what became orphaned/missing; mirror the saved flags so a cleared flag
 *  disappears too. Only these two backend-owned flags are copied, never titles or other state. */
export function mirrorSyncFlags(rows: Map<string, RowRef>, saved: SessionMeta[]): void {
  for (const meta of saved) {
    const row = rows.get(meta.id);
    if (!row || row.meta.session !== meta.session || row.meta.host !== meta.host) continue;
    if (meta.missing) row.meta.missing = true; else delete row.meta.missing;
    if (meta.maestriOrphan) row.meta.maestriOrphan = true; else delete row.meta.maestriOrphan;
  }
}
