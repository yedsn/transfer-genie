import { test, expect } from '@playwright/test';

test.use({ channel: 'msedge', viewport: { width: 560, height: 420 } });

async function openDraft(page, backgroundOpacity) {
  await page.addInitScript((backgroundOpacity) => {
    const events = {};
    window.actions = [];
    window.__TAURI__ = {
      core: { invoke: async (command, args) => {
        if (command === 'read_desktop_editor') return {
          tab: { id: 'A', title: '长标题草稿'.repeat(10), text: '对照编辑', format: 'text' },
          geometry: { pinned: true }, settings: { backgroundOpacity }, active: true,
        };
        if (command === 'pin_desktop_editor') return args;
        if (command === 'desktop_editor_action') {
          window.actions.push(args);
          events['desktop-editor-ack']({ payload: { request: args.payload.request } });
        }
      } },
      event: { listen: async (event, handler) => { events[event] = handler; return () => {}; } },
    };
  }, backgroundOpacity);
  await page.goto('/draft-editor.html');
  await expect(page.locator('.cw-textarea')).toHaveValue('对照编辑');
}

// Sample rendered pixels so an opaque body or a new Editor.md layer cannot hide the desktop.
async function alphaAt(page, x, y) {
  const png = await page.screenshot({ omitBackground: true, clip: { x, y, width: 1, height: 1 } });
  return page.evaluate(async data => {
    const image = new Image();
    image.src = 'data:image/png;base64,' + data;
    await image.decode();
    const context = document.createElement('canvas').getContext('2d');
    context.drawImage(image, 0, 0);
    return context.getImageData(0, 0, 1, 1).data[3];
  }, png.toString('base64'));
}

test('background opacity preserves content, keyboard control and the pin state', async ({ page }) => {
  await openDraft(page);
  const toggle = page.getByRole('button', { name: '背景不透明度' });
  const slider = page.getByRole('slider');
  expect(await alphaAt(page, 230, 220)).toBe(255);
  await toggle.click();
  await expect(slider).toBeFocused();
  await slider.press('ArrowLeft');
  await expect(slider).toHaveValue('99');
  await page.getByRole('button', { name: '半透明' }).click();
  await page.keyboard.press('Escape');
  await expect(toggle).toBeFocused();
  await expect(slider).toBeHidden();
  await page.getByRole('button', { name: '解除置顶' }).click();
  await expect(page.locator('.pin-action')).toHaveAttribute('aria-pressed', 'false');
  expect(await alphaAt(page, 230, 220)).toBeCloseTo(128, -1);
  await expect(page.locator('.cw-textarea')).toHaveCSS('opacity', '1');
  await toggle.click();
  await page.getByRole('button', { name: '完全不透明' }).click();
  await page.locator('.cw-textarea').click();
  await expect(slider).toBeHidden();
  expect(await alphaAt(page, 230, 220)).toBe(255);
  expect(await page.evaluate(() => window.actions.map(a => [a.action, a.payload.value])))
    .toEqual([['opacity', 99], ['opacity', 50], ['opacity', 100]]);
});

test('restored opacity reaches both Markdown panes and narrow controls remain usable', async ({ page }) => {
  await openDraft(page, 65);
  await page.getByText('Markdown', { exact: true }).click();
  await expect(page.locator('[data-markdown-ready]')).toBeVisible();
  await expect(page.locator('.editormd-preview-container')).toContainText('对照编辑');
  for (const x of [180, 390]) expect(await alphaAt(page, x, 260)).toBeCloseTo(166, -1);
  await page.setViewportSize({ width: 300, height: 220 });
  for (const name of ['插入图片', '发送', '背景不透明度', '关闭并收回']) {
    await expect(page.getByRole('button', { name, exact: true })).toBeInViewport({ ratio: 1 });
  }
  expect((await page.locator('.CodeMirror').boundingBox()).height).toBeGreaterThan(70);
  await page.getByRole('button', { name: '背景不透明度' }).click();
  await expect(page.locator('#opacity-panel')).toBeInViewport({ ratio: 1 });
  await page.getByRole('slider').press('Home');
  await expect(page.getByRole('slider')).toHaveValue('40');
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: '发送' }).click();
  await expect(page.locator('.detached-send-confirm')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('button', { name: '发送' })).toBeVisible();
});

test('window opacity stays with its own draft across geometry changes and restart', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'userAgent', { value: 'Mozilla/5.0 (Macintosh) Test' });
    const tab = id => ({ id, title: '同名', kind: 'draft', text: id, format: 'text' });
    const initial = {
      panes: [{ id: 'left', activeTabId: 'X', tabs: [tab('X')] }],
      activePaneId: 'left', paneOrder: ['left'], layout: 'single',
      detachedTabs: ['A', 'B'].map(id => ({ tab: tab(id), window: { pinned: true } })),
    };
    const events = window.draftEvents = {};
    const opened = window.openedDrafts = {};
    window.__TAURI_INTERNALS__ = { metadata: { currentWindow: { label: 'main' } } };
    window.__TAURI__ = {
      core: { invoke: async (command, args) => {
        switch (command) {
          case 'get_desktop_workspace': return { revision: 1, snapshot: localStorage.testSnapshot || JSON.stringify(initial) };
          case 'save_desktop_workspace': localStorage.testSnapshot = args.snapshot; return args.revision + 1;
          case 'open_desktop_editor': opened[args.tab.id] = args.settings.backgroundOpacity; return 'draft-' + args.tab.id;
          case 'activate_desktop_editor': return { pinned: true };
        }
      } },
      event: { listen: async (name, cb) => { events[name] = cb; return () => {}; } },
    };
  });
  await page.goto('/');
  await expect.poll(() => page.evaluate(() => window.openedDrafts)).toEqual({ A: 100, B: 100 });
  await page.evaluate(() => {
    const source = { label: 'draft-A', tabId: 'A' };
    window.draftEvents['desktop-editor-action']({ payload: { ...source, payload: { action: 'opacity', data: { request: 1, value: 55 } } } });
    window.draftEvents['desktop-editor-geometry']({ payload: { ...source, payload: { pinned: false, x: 200 } } });
  });
  await expect.poll(() => page.evaluate(() => JSON.parse(localStorage.testSnapshot || '{}').detachedTabs?.[0]))
    .toMatchObject({ backgroundOpacity: 55, window: { pinned: false, x: 200 } });
  await page.reload();
  await expect.poll(() => page.evaluate(() => window.openedDrafts)).toEqual({ A: 55, B: 100 });
});
