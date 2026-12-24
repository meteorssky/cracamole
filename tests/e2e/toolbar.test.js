// Which toolbar items stay on the single row (run: node --test toolbar.test.js).
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const load = () => import(pathToFileURL(path.join(__dirname, '../../web/js/views/drawer.js')).href);
const live = { hasSession: true, connected: true };

test('wide bar keeps labels, fullscreen and disconnect', async () => {
  const { toolbarLayout } = await load();
  assert.deepStrictEqual(toolbarLayout(1280, live),
    { labels: true, sessionGroup: true, pasteGroup: true, recent: 'bar', tools: 'menu', fullscreen: 'bar', disconnect: 'bar' });
});

test('recent hosts and connection tools are on the row when they fit', async () => {
  const { toolbarLayout, TOOLBAR_RECENT_MIN, TOOLBAR_TOOLS_MIN } = await load();
  const at = width => { const { recent, tools } = toolbarLayout(width, live); return [recent, tools]; };
  assert.deepStrictEqual(at(TOOLBAR_RECENT_MIN - 1), ['menu', 'menu']);
  assert.deepStrictEqual(at(TOOLBAR_RECENT_MIN), ['bar', 'menu']);
  assert.deepStrictEqual(at(TOOLBAR_TOOLS_MIN), ['bar', 'bar']);
});

test('labels go first, then fullscreen and disconnect move into the menu', async () => {
  const { toolbarLayout, TOOLBAR_LABELS_MIN, TOOLBAR_SESSION_MIN } = await load();
  assert.strictEqual(toolbarLayout(TOOLBAR_LABELS_MIN, live).labels, true);
  const icons = toolbarLayout(TOOLBAR_LABELS_MIN - 1, live);
  assert.strictEqual(icons.labels, false);
  assert.strictEqual(icons.fullscreen, 'bar');
  assert.strictEqual(toolbarLayout(TOOLBAR_SESSION_MIN, live).disconnect, 'bar');
  const narrow = toolbarLayout(TOOLBAR_SESSION_MIN - 1, live);
  assert.deepStrictEqual([narrow.fullscreen, narrow.disconnect, narrow.pasteGroup], ['menu', 'menu', true]);
});

test('without a session the middle group is gone and fullscreen stays reachable', async () => {
  const { toolbarLayout } = await load();
  for (const width of [320, 1920]) {
    const layout = toolbarLayout(width);
    assert.deepStrictEqual(
      [layout.sessionGroup, layout.pasteGroup, layout.fullscreen, layout.disconnect],
      [false, false, 'menu', 'none']);
  }
});

test('while connecting there is no paste group but the session can be dropped', async () => {
  const { toolbarLayout } = await load();
  const layout = toolbarLayout(1024, { hasSession: true, connected: false });
  assert.deepStrictEqual([layout.pasteGroup, layout.disconnect], [false, 'bar']);
});

test('short screens start collapsed until the user expands', async () => {
  const { shouldAutoCollapse } = await load();
  assert.strictEqual(shouldAutoCollapse(390, false), true);
  assert.strictEqual(shouldAutoCollapse(500, false), false);
  assert.strictEqual(shouldAutoCollapse(390, true), false);
});

test('every toolbar id appears exactly once', () => {
  const html = fs.readFileSync(path.join(__dirname, '../../web/index.html'), 'utf8');
  const ids = ['statusbar', 'toggle-library', 'back-to-menu', 'status-dot', 'terminal-status', 'session-chip',
    'chip-dot', 'terminal-name', 'status-meta', 'recent-connections', 'quick-paste', 'toggle-clipboard',
    'toggle-stats', 'toggle-keybar', 'send-cad', 'collapse-chrome', 'toggle-fullscreen', 'open-logs',
    'keep-sessions', 'disconnect', 'theme-toggle', 'logout', 'toolbar-more', 'toolbar-menu'];
  for (const id of ids) assert.strictEqual(html.split(`id="${id}"`).length - 1, 1, id);
});
