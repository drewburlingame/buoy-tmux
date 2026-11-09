import { strict as assert } from 'node:assert';
import { fire, js, loadFixture, screenshotIfRequested, session } from './tauri-ui-harness.js';

// Keep all demonstration labels fictional; never copy names or IDs from live session metadata.
const fixtures = () => [
  session(1, 'Demo Workspace Alpha / Demo Engineering / demo_shell_alpha', 'plain'),
  session(2, 'Demo Workspace Alpha / Demo Engineering / demo_shell_beta', 'plain'),
  session(3, 'Demo Workspace Alpha / Demo Planning / demo_review_alpha', 'plain'),
  session(4, 'Demo Workspace Alpha / Demo Planning / demo_review_beta', 'plain'),
  session(5, 'Demo Workspace Alpha / Demo Automation / demo_build', 'plain'),
  session(6, 'Demo Workspace Beta / Demo Engineering / demo_shell_alpha', 'plain'),
  session(7, '/srv/development', 'plain'),
];
const clickGroup = (path: string[]) => js(`Array.from(document.querySelectorAll('.session-group-toggle')).find(el =>
  el.dataset.groupKey === ${JSON.stringify(JSON.stringify(path))}).click()`);
const groupState = (path: string[]) => js(`(() => {
  const el = Array.from(document.querySelectorAll('.session-group-toggle')).find(el =>
    el.dataset.groupKey === ${JSON.stringify(JSON.stringify(path))});
  return { expanded: el.getAttribute('aria-expanded'), count: el.querySelector('.group-count').textContent,
    active: el.parentElement.classList.contains('contains-active'), unread: !!el.querySelector('.notification-dot') };
})()`);
const lifecycle = () => js(`window.__invocations.filter(([name]) =>
  ['create_session','session_input','session_detach','session_close','session_kill','session_force_reconnect'].includes(name))`);

// As in gui-reorder: bridge the embedded driver's mouse events to PointerEvents, preserving
// native hit-testing and the held-button sequence rather than directly invoking renderer code.
async function pointerBridge(): Promise<void> {
  await js(`(() => {
    if (window.__sidebarPointerBridge) return;
    window.__sidebarPointerBridge = true;
    let pressed = false;
    const emit = (target, type, e, buttons) => target.dispatchEvent(new PointerEvent(type, {
      bubbles:true, cancelable:true, pointerId:71, pointerType:'mouse', isPrimary:true,
      button:0, buttons, clientX:e.clientX, clientY:e.clientY,
    }));
    document.addEventListener('mousedown', e => {
      if (e.button !== 0) return;
      pressed = true; emit(e.target, 'pointerdown', e, 1);
    }, true);
    document.addEventListener('mousemove', e => { if (pressed) emit(window, 'pointermove', e, 1); }, true);
    document.addEventListener('mouseup', e => {
      if (pressed) { pressed = false; emit(window, 'pointerup', e, 0); }
    }, true);
  })()`);
}

async function drag(selector: string, dx: number, dy: number): Promise<void> {
  const point = await js(`(() => {
    const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect();
    return { x:Math.round(r.left + r.width / 2), y:Math.round(r.top + r.height / 2) };
  })()`);
  let gesture = browser.action('pointer', { parameters: { pointerType: 'mouse' } })
    .move({ x: point.x, y: point.y, origin: 'viewport', duration: 0 }).down({ button: 0 });
  for (let i = 1; i <= 8; i++) {
    gesture = gesture.pause(25).move({
      x: Math.round(point.x + dx * i / 8), y: Math.round(point.y + dy * i / 8),
      origin: 'viewport', duration: 25,
    });
  }
  await gesture.up({ button: 0 }).perform();
  await browser.pause(250);
}

describe('Tauri UI: hierarchical resizable sidebar', () => {
  beforeEach(async () => {
    await browser.setWindowSize(1100, 800);
    await js(`localStorage.removeItem('buoy.sidebar.v1')`);
    await loadFixture(fixtures());
    await pointerBridge();
  });
  after(async () => {
    await js(`localStorage.removeItem('buoy.sidebar.v1')`);
    await loadFixture([]);
  });

  it('collapses independent prefixes without changing terminal identity or lifecycle', async () => {
    assert.equal((await groupState(['Demo Workspace Alpha'])).count, '5');
    assert.equal((await groupState(['Demo Workspace Alpha', 'Demo Engineering'])).count, '2');
    assert.equal(await $('.session[data-id="s1"] .name').getText(), 'demo_shell_alpha');
    assert.equal(await $('.session[data-id="s7"] .name').getText(), '/srv/development');
    assert.ok((await $('.session[data-id="s1"] .name').getAttribute('title'))?.includes('Demo Workspace Alpha / Demo Engineering / demo_shell_alpha'));
    await js(`window.__sidebarOriginalTerminal = document.querySelector('#term .xterm')`);
    const calls = await lifecycle();
    await clickGroup(['Demo Workspace Alpha', 'Demo Engineering']);
    assert.equal(await $('.session[data-id="s1"]').isDisplayed(), false);
    assert.equal(await $('.session[data-id="s3"]').isDisplayed(), true);
    assert.equal((await groupState(['Demo Workspace Alpha', 'Demo Engineering'])).active, true);
    await clickGroup(['Demo Workspace Alpha']);
    assert.equal(await $('.session[data-id="s3"]').isDisplayed(), false);
    assert.equal(await $('.session[data-id="s6"]').isDisplayed(), true);
    await clickGroup(['Demo Workspace Alpha']);
    assert.equal((await groupState(['Demo Workspace Alpha', 'Demo Engineering'])).expanded, 'false');
    assert.equal((await groupState(['Demo Workspace Beta', 'Demo Engineering'])).expanded, 'true');
    await fire('data', { id: 's2', data: '\u001b]9;Background update\u0007' });
    await browser.waitUntil(async () => (await groupState(['Demo Workspace Alpha'])).unread);
    assert.equal((await groupState(['Demo Workspace Alpha', 'Demo Engineering'])).unread, true);
    assert.equal(await js(`window.__sidebarOriginalTerminal === document.querySelector('#term .xterm')`), true);
    assert.deepEqual(await lifecycle(), calls);
    await loadFixture(fixtures());
    assert.equal((await groupState(['Demo Workspace Alpha', 'Demo Engineering'])).expanded, 'false');
    assert.equal(await js(`document.querySelectorAll('#sessions .session').length`), 7);
    assert.deepEqual(await js('window.__errs'), []);
  });

  it('resizes by native pointer input, remembers width, and refits the existing terminal', async () => {
    await js(`window.__sidebarOriginalTerminal = document.querySelector('#term .xterm')`);
    const calls = await lifecycle();
    await drag('#sidebar-resize', 220, 0);
    const width = await js(`document.getElementById('sidebar').getBoundingClientRect().width`);
    assert.ok(width >= 390 && width <= 420, `dragged sidebar width ${width}`);
    assert.equal(await js(`JSON.parse(localStorage.getItem('buoy.sidebar.v1')).width`), width);
    assert.equal(await js(`window.__sidebarOriginalTerminal === document.querySelector('#term .xterm')`), true);
    assert.deepEqual(await lifecycle(), calls);
    const resizes = await js(`window.__invocations.filter(([name]) => name === 'session_resize')`);
    assert.ok(resizes.length >= 2, 'initial and settled-sidebar layouts both fit the terminal');
    assert.equal(await $('#sidebar-resize').getAttribute('role'), 'separator');
    await loadFixture(fixtures());
    assert.equal(await js(`document.getElementById('sidebar').getBoundingClientRect().width`), width);
    await screenshotIfRequested(null, 'BUOY_SIDEBAR_SCREENSHOT');
    await $('#collapse-sidebar').click();
    assert.equal(await $('#sidebar-resize').isDisplayed(), false);
    await $('#restore-sidebar').click();
    assert.equal(await js(`document.getElementById('sidebar').getBoundingClientRect().width`), width);
  });

  it('supports keyboard bounds, viewport clamping, cancelled gestures, and reset', async () => {
    await js(`document.getElementById('sidebar-resize').dispatchEvent(new KeyboardEvent('keydown', { key:'End', bubbles:true, cancelable:true }))`);
    assert.equal(await js(`document.getElementById('sidebar').getBoundingClientRect().width`), 640);
    await browser.setWindowSize(600, 800);
    await browser.pause(150);
    const narrow = await js(`({ width:document.getElementById('sidebar').getBoundingClientRect().width, viewport:innerWidth })`);
    assert.ok(narrow.width <= narrow.viewport * .6);
    assert.equal(await js(`JSON.parse(localStorage.getItem('buoy.sidebar.v1')).width`), 640);
    await browser.setWindowSize(1100, 800);
    await browser.pause(150);
    assert.equal(await js(`document.getElementById('sidebar').getBoundingClientRect().width`), 640);
    await js(`(() => {
      const handle = document.getElementById('sidebar-resize');
      handle.dispatchEvent(new PointerEvent('pointerdown', { button:0, pointerId:72, clientX:640 }));
      window.dispatchEvent(new PointerEvent('pointermove', { pointerId:72, clientX:350 }));
      window.dispatchEvent(new PointerEvent('pointercancel', { pointerId:72 }));
    })()`);
    assert.equal(await js(`document.getElementById('sidebar').getBoundingClientRect().width`), 640);
    await js(`document.getElementById('sidebar-resize').dispatchEvent(new MouseEvent('dblclick', { bubbles:true }))`);
    assert.equal(await js(`document.getElementById('sidebar').getBoundingClientRect().width`), 184);
    assert.equal(await js(`JSON.parse(localStorage.getItem('buoy.sidebar.v1')).width`), null);
  });

  it('reorders siblings by native drag and renames using the complete title', async () => {
    const pitch = await js(`document.querySelector('.session[data-id="s2"]').getBoundingClientRect().top -
      document.querySelector('.session[data-id="s1"]').getBoundingClientRect().top`);
    await drag('.session[data-id="s1"] .name', 0, pitch + 6);
    const orders = await js(`window.__reorders`);
    assert.deepEqual(orders.at(-1), ['s2', 's1', 's3', 's4', 's5', 's6', 's7']);
    assert.equal(await js(`document.querySelector('.session.active').dataset.id`), 's1');
    await js(`document.querySelector('.session[data-id="s2"] .name').dispatchEvent(new KeyboardEvent('keydown', { key:'F2', bubbles:true }))`);
    await browser.waitUntil(async () => js(`!!document.querySelector('.rename-input')`));
    assert.equal(await $('.rename-input').getValue(), 'Demo Workspace Alpha / Demo Engineering / demo_shell_beta');
    await js(`(() => {
      const input = document.querySelector('.rename-input');
      input.value = 'Demo Workspace Alpha / Demo Planning / demo_renamed';
      input.dispatchEvent(new Event('input', { bubbles:true }));
      input.dispatchEvent(new KeyboardEvent('keydown', { key:'Enter', bubbles:true, cancelable:true }));
    })()`);
    await browser.waitUntil(async () => (await groupState(['Demo Workspace Alpha', 'Demo Planning'])).count === '3');
    assert.equal(await $('.session[data-id="s2"] .name').getText(), 'demo_renamed');
    assert.equal((await groupState(['Demo Workspace Alpha', 'Demo Engineering'])).count, '1');
    assert.deepEqual(await js('window.__errs'), []);
  });

  it('renders hostile prefixes as text and keeps deeper branches independently collapsible', async () => {
    await loadFixture([
      session(1, 'Project / Floor / Nested / leaf', 'plain'),
      session(2, '<img src=x onerror=bad> / Ground / terminal', 'plain'),
    ]);
    assert.equal(await js(`document.querySelectorAll('#sessions img').length`), 0);
    await clickGroup(['Project', 'Floor', 'Nested']);
    assert.equal(await $('.session[data-id="s1"]').isDisplayed(), false);
    await clickGroup(['Project']);
    await clickGroup(['Project']);
    assert.equal((await groupState(['Project', 'Floor', 'Nested'])).expanded, 'false');
    assert.equal(await $('.session[data-id="s2"]').isDisplayed(), true);
    assert.deepEqual(await js('window.__errs'), []);
  });
});
