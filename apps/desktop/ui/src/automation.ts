// Real discovery UI only. No arbitrary DOM selectors, terminal bytes, or submit action.
export type AutomationRequest =
  | { command: 'inspect' | 'open_import' | 'discover' }
  | { command: 'set_kind'; kind: 'local' | 'remote' }
  | { command: 'set_host'; host: string };

interface Envelope { id: number; request: AutomationRequest }

function element<T extends HTMLElement>(doc: Document, id: string): T {
  const node = doc.getElementById(id);
  if (!node) throw new Error(`Discovery control unavailable: ${id}`);
  return node as T;
}

function text(value: string | null | undefined, limit = 512): string {
  return Array.from(value || '').slice(0, limit).join('');
}

export function inspectDiscovery(doc: Document) {
  const container = element(doc, 'tmux-discovery');
  const rows = Array.from(container.querySelectorAll<HTMLElement>('.discovered-session'))
    .slice(0, 256)
    .map(row => {
      const name = row.querySelector<HTMLElement>('.session-name');
      const detail = row.querySelector<HTMLElement>('.session-meta');
      return {
        label: text(name?.textContent),
        tmuxName: text(name?.title, 128),
        detail: text(detail?.title),
      };
    });
  return {
    dialogOpen: element<HTMLDialogElement>(doc, 'dialog').open,
    importMode: element(doc, 'f-import-mode').getAttribute('aria-pressed') === 'true',
    kind: element<HTMLSelectElement>(doc, 'f-kind').value,
    host: text(element<HTMLInputElement>(doc, 'f-host').value, 255),
    busy: element<HTMLButtonElement>(doc, 'f-discover').disabled,
    error: text(element(doc, 'f-err').textContent, 1200),
    message: rows.length ? '' : text(container.textContent, 1200),
    sessions: rows,
    rowsTruncated: container.querySelectorAll('.discovered-session').length > 256,
    workspaceCount: doc.querySelectorAll('#sessions .session').length,
  };
}

function requireImport(doc: Document): void {
  if (!element<HTMLDialogElement>(doc, 'dialog').open
      || element(doc, 'f-import-mode').getAttribute('aria-pressed') !== 'true') {
    throw new Error('Open the import dialog first');
  }
}

export function executeAutomation(doc: Document, request: AutomationRequest) {
  switch (request.command) {
    case 'inspect':
      break;
    case 'open_import':
      if (element<HTMLDialogElement>(doc, 'dialog').open) {
        element(doc, 'f-import-mode').click();
      } else {
        element(doc, 'empty-import').click();
      }
      break;
    case 'set_kind':
      requireImport(doc);
      if (request.kind !== 'local' && request.kind !== 'remote') throw new Error('Invalid kind');
      element(doc, request.kind === 'local' ? 'f-local' : 'f-remote').click();
      break;
    case 'set_host': {
      requireImport(doc);
      if (typeof request.host !== 'string' || request.host.length > 255
          || /[\u0000-\u001f\u007f]/.test(request.host)) throw new Error('Invalid host');
      const field = element<HTMLInputElement>(doc, 'f-host');
      field.value = request.host;
      const EventType = doc.defaultView?.Event || Event;
      field.dispatchEvent(new EventType('input', { bubbles: true }));
      break;
    }
    case 'discover': {
      requireImport(doc);
      const button = element<HTMLButtonElement>(doc, 'f-discover');
      if (button.disabled) throw new Error('Discovery is already running');
      button.click();
      break;
    }
    default:
      throw new Error('Unsupported automation command');
  }
  return inspectDiscovery(doc);
}

export async function installAutomation(win: Window): Promise<boolean> {
  if (win.__BUOY_AUTOMATION_ENABLED__ !== true || win.__BUOY_UI_TEST__) return false;
  await win.__TAURI__.event.listen<Envelope>('buoy:automation-request', event => {
    const envelope = event.payload;
    if (!Number.isSafeInteger(envelope?.id) || envelope.id < 1) return;
    let result;
    try {
      result = { ok: true, result: executeAutomation(win.document, envelope.request) };
    } catch (error) {
      result = { ok: false, error: error instanceof Error ? error.message : 'UI command failed' };
    }
    void win.__TAURI__.core.invoke('automation_reply', { id: envelope.id, result }).catch(() => {});
  });
  await win.__TAURI__.core.invoke('automation_ready');
  return true;
}
