export const sidebarStorageKey = 'buoy.sidebar.v1';
export interface SidebarPreferences { width: number | null; collapsed: Set<string> }
type SidebarStorage = Pick<Storage, 'getItem' | 'setItem'>;
export interface SidebarLeaf { kind: 'session'; id: string; label: string }
export interface SidebarGroup {
  kind: 'group';
  key: string;
  path: string[];
  label: string;
  ids: string[];
  children: SidebarNode[];
}
export type SidebarNode = SidebarLeaf | SidebarGroup;

// A spaced delimiter is presentation metadata, not a filesystem path separator.
export function sidebarPath(title: string): string[] {
  const parts = title.split(' / ').map(part => part.trim());
  return parts.length <= 64 && parts.every(Boolean) ? parts : [title];
}

export function buildSidebarTree(sessions: Array<{ id: string; title: string }>): SidebarNode[] {
  const roots: SidebarNode[] = [];
  const groups = new Map<string, SidebarGroup>();
  for (const session of sessions) {
    const path = sidebarPath(session.title);
    let children = roots;
    for (let i = 0; i < path.length - 1; i++) {
      const prefix = path.slice(0, i + 1);
      const key = JSON.stringify(prefix);
      let group = groups.get(key);
      if (!group) {
        group = { kind: 'group', key, path: prefix, label: path[i]!, ids: [], children: [] };
        groups.set(key, group);
        children.push(group);
      }
      group.ids.push(session.id);
      children = group.children;
    }
    children.push({ kind: 'session', id: session.id, label: path[path.length - 1]! });
  }
  return roots;
}

export function reorderSidebarSiblings(
  sessions: Array<{ id: string; title: string }>, fromId: string, toId: string,
): string[] {
  const from = sessions.find(session => session.id === fromId);
  const prefix = (title: string) => JSON.stringify(sidebarPath(title).slice(0, -1));
  if (!from) return sessions.map(session => session.id);
  const siblings = sessions.filter(session => prefix(session.title) === prefix(from.title)).map(session => session.id);
  const start = siblings.indexOf(fromId), end = siblings.indexOf(toId);
  if (start < 0 || end < 0) return sessions.map(session => session.id);
  siblings.splice(start, 1);
  siblings.splice(end, 0, fromId);
  let index = 0;
  return sessions.map(session => prefix(session.title) === prefix(from.title) ? siblings[index++]! : session.id);
}

export function readSidebarPreferences(storage?: SidebarStorage): SidebarPreferences {
  const result: SidebarPreferences = { width: null, collapsed: new Set() };
  try {
    const raw = storage?.getItem(sidebarStorageKey);
    if (!raw || raw.length > 131072) return result;
    const saved: unknown = JSON.parse(raw);
    if (!saved || typeof saved !== 'object') return result;
    const { width, collapsed } = saved as Record<string, unknown>;
    if (typeof width === 'number' && Number.isFinite(width) && width >= 160 && width <= 640) result.width = width;
    if (Array.isArray(collapsed)) {
      for (const key of collapsed.slice(0, 1024)) {
        if (typeof key !== 'string' || key.length > 4096) continue;
        try {
          const path: unknown = JSON.parse(key);
          if (Array.isArray(path) && path.length && path.length <= 64
              && path.every(part => typeof part === 'string' && part.length)) result.collapsed.add(key);
        } catch (_) {}
      }
    }
  } catch (_) { /* Layout remains usable with malformed or unavailable storage. */ }
  return result;
}

export function saveSidebarPreferences(preferences: SidebarPreferences, storage?: SidebarStorage): void {
  try {
    storage?.setItem(sidebarStorageKey, JSON.stringify({
      width: preferences.width, collapsed: [...preferences.collapsed].slice(-1024),
    }));
  } catch (_) {}
}

export function sidebarWidthBounds(viewport: number): { min: number; max: number } {
  const min = Math.min(160, Math.max(80, viewport - 160));
  return { min, max: Math.max(min, Math.min(640, Math.floor(viewport * .6))) };
}

export function installSidebarResize(
  sidebar: HTMLElement,
  preferences: () => SidebarPreferences,
  save: () => void,
  enabled: () => boolean,
  onResize: () => void,
): { refresh(): void } {
  const divider = document.createElement('div');
  divider.id = 'sidebar-resize';
  divider.tabIndex = 0;
  divider.setAttribute('role', 'separator');
  divider.setAttribute('aria-orientation', 'vertical');
  divider.setAttribute('aria-controls', sidebar.id);
  divider.setAttribute('aria-label', 'Resize sidebar');
  divider.title = 'Drag to resize · Arrow keys to adjust · Double-click to reset';
  sidebar.after(divider);
  const clamp = (width: number) => {
    const { min, max } = sidebarWidthBounds(window.innerWidth);
    return Math.max(min, Math.min(max, width));
  };
  const describe = () => {
    const { min, max } = sidebarWidthBounds(window.innerWidth);
    divider.setAttribute('aria-valuemin', String(min));
    divider.setAttribute('aria-valuemax', String(max));
    divider.setAttribute('aria-valuenow', String(Math.round(sidebar.getBoundingClientRect().width)));
  };
  const apply = (width: number | null) => {
    if (width == null || !enabled()) sidebar.style.removeProperty('--sidebar-width');
    else sidebar.style.setProperty('--sidebar-width', `${clamp(width)}px`);
    describe();
  };
  const refresh = () => {
    divider.hidden = !enabled();
    apply(preferences().width);
  };
  const commit = (width: number | null) => {
    // Store a portable preferred width; temporary viewport clamping does not overwrite it.
    preferences().width = width == null ? null : Math.max(160, Math.min(640, width));
    apply(preferences().width);
    save();
  };
  let cancelDrag: (() => void) | undefined;
  divider.addEventListener('pointerdown', event => {
    if (event.button !== 0 || !enabled() || cancelDrag) return;
    event.preventDefault();
    divider.focus();
    const startX = event.clientX;
    const startWidth = sidebar.getBoundingClientRect().width;
    const previous = preferences().width;
    const pointerId = event.pointerId;
    let width = startWidth;
    document.body.classList.add('resizing-sidebar');
    const move = (e: PointerEvent) => {
      if (e.pointerId !== pointerId) return;
      e.preventDefault();
      width = clamp(startWidth + e.clientX - startX);
      apply(width);
    };
    const finish = (persist: boolean) => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', cancel);
      window.removeEventListener('blur', cancel);
      document.body.classList.remove('resizing-sidebar');
      cancelDrag = undefined;
      if (persist) commit(width); else apply(previous);
    };
    const up = (e: PointerEvent) => { if (e.pointerId === pointerId) finish(true); };
    const cancel = () => finish(false);
    cancelDrag = cancel;
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    window.addEventListener('pointercancel', cancel);
    window.addEventListener('blur', cancel);
  });
  divider.addEventListener('keydown', event => {
    if (!enabled()) return;
    const current = sidebar.getBoundingClientRect().width;
    const step = event.shiftKey ? 40 : 10;
    const bounds = sidebarWidthBounds(window.innerWidth);
    const width = event.key === 'ArrowLeft' ? current - step
      : event.key === 'ArrowRight' ? current + step
      : event.key === 'Home' ? bounds.min : event.key === 'End' ? bounds.max : undefined;
    if (width == null) return;
    event.preventDefault();
    commit(clamp(width));
  });
  divider.addEventListener('dblclick', () => { if (enabled()) commit(null); });
  new ResizeObserver(() => { describe(); onResize(); }).observe(sidebar);
  window.addEventListener('resize', refresh);
  refresh();
  return { refresh: () => { cancelDrag?.(); refresh(); } };
}
