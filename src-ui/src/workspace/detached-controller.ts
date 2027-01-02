import { reactive } from "vue";
import { attachDraftState, commitWorkspaceTransfer, composerStore, detachDraftState, nativeWorkspace, workspaceStatus, type ComposerState, type DetachedDraft, type DraftTab } from "./composer-store";

const tauri = (window as any).__TAURI__;
export const editorInvoke = (command: string, args?: Record<string, unknown>) => tauri.core.invoke(command, args);
export const editorListen = (event: string, handler: (payload: any) => void): Promise<() => void> => tauri.event.listen(event, ({ payload }: any) => handler(payload));
export const canDetach = nativeWorkspace && /Macintosh|Windows/i.test(navigator.userAgent);

export function editorOpacity(value: unknown) {
  return typeof value === "number" && Number.isInteger(value) && value >= 40 && value <= 100 ? value : 100;
}

type Destination = { paneId: string; anchorId?: string; after?: boolean; zone?: string };
export type DragPoint = { x: number; y: number; onMain: boolean; outsideMain: boolean; clientX: number; clientY: number; pressed: boolean; cancelled: boolean };
export const incomingDrop = reactive<{ target: Destination | null }>({ target: null });
const sessions = new Map<string, { label: string; revision: number; sending?: boolean; sentRevision?: number }>();
let operations: Promise<unknown> = Promise.resolve();
function enqueue(operation: () => Promise<unknown>) {
  operations = operations.then(operation).catch(error => { workspaceStatus.error = String(error); });
}

export function captureWindowDrag(update: (point: DragPoint) => void, end: (point: DragPoint | null) => void) {
  let running = true;
  function finish(point: DragPoint | null) {
    if (!running) return;
    running = false;
    window.removeEventListener("keydown", escape, true);
    end(point);
  }
  function escape(event: KeyboardEvent) {
    if (event.key !== "Escape") return;
    event.preventDefault();
    event.stopImmediatePropagation();
    finish(null);
  }
  window.addEventListener("keydown", escape, true);
  async function poll() {
    try {
      const point: DragPoint = await editorInvoke("desktop_workspace_pointer");
      if (!running) return;
      if (point.cancelled || !point.pressed) finish(point.cancelled ? null : point);
      else {
        update(point);
        window.setTimeout(poll, 45);
      }
    } catch { finish(null); }
  }
  void poll();
  return () => finish(null);
}

function detachedById(state: ComposerState, id: string) {
  return state.detachedTabs?.find(entry => entry.tab.id === id);
}

async function closeEditor(label: string) {
  await editorInvoke("close_desktop_editor", { label });
}

async function openEditor(tab: DraftTab, geometry: DetachedDraft["window"], existing: boolean, fromDrag = false) {
  const settings = (window as any).transferGenieVue?.store?.settingsForm;
  const label = await editorInvoke("open_desktop_editor", {
    tab, initialGeometry: geometry, fromDrag,
    settings: {
      sendHotkey: settings?.sendHotkey, shortcutsEnabled: settings?.shortcutsEnabled,
      backgroundOpacity: editorOpacity(detachedById(composerStore.state, tab.id)?.backgroundOpacity),
    },
  });
  try {
    if (!existing && !await commitWorkspaceTransfer(state => detachDraftState(state, tab.id, geometry))) {
      throw new Error("草稿已变化或无法保存，未移出工作区");
    }
    const entry = detachedById(composerStore.state, tab.id);
    if (!entry) throw new Error("草稿已关闭");
    sessions.set(tab.id, { label, revision: 0 });
    const actual = await editorInvoke("activate_desktop_editor", { label, tab: entry.tab });
    composerStore.setDetachedWindow(tab.id, { window: actual });
  } catch (error) {
    sessions.delete(tab.id);
    await closeEditor(label);
    await commitWorkspaceTransfer(state => attachDraftState(state, tab.id));
    throw error;
  }
}

export function detachDesktopDraft(tabId: string, point?: Pick<DragPoint, "x" | "y">) {
  enqueue(async () => {
    const tab = composerStore.getDraft(tabId);
    if (!tab) return;
    const geometry: DetachedDraft["window"] = { pinned: true };
    if (point) {
      geometry.x = Math.round(point.x);
      geometry.y = Math.round(point.y);
    }
    await openEditor(tab, geometry, false, !!point);
  });
}

export async function installDetachedEditors(hitTest: (point: DragPoint) => Destination | null, send: (draft: DraftTab) => Promise<boolean>) {
  if (!canDetach) return;
  await Promise.all([
    editorListen("desktop-editor-action", ({ tabId, label, payload }) => {
      const session = sessions.get(tabId);
      if (session?.label !== label) return;
      const { action, data } = payload;
      if (action === "preview") {
        incomingDrop.target = data?.onMain ? hitTest(data) : null;
        return;
      }
      if (action === "return") incomingDrop.target = null;
      enqueue(async () => {
        if (sessions.get(tabId) !== session) return;
        const reply = (error?: string) => editorInvoke("acknowledge_desktop_editor", { label, payload: { request: data.request, error } });
        try {
          if (action === "edit") {
            if (data.revision > session.revision) {
              const saved = await commitWorkspaceTransfer(state => {
                const current = detachedById(state, tabId);
                if (!current || typeof data.text !== "string" || !["text", "markdown"].includes(data.format)) return state;
                return { ...state, detachedTabs: state.detachedTabs!.map(entry => entry === current ? { ...entry, tab: { ...entry.tab, text: data.text, format: data.format } } : entry) };
              });
              if (!saved) throw new Error("保存草稿失败，请重试");
              session.revision = data.revision;
            }
          } else if (action === "opacity") {
            composerStore.setDetachedWindow(tabId, { backgroundOpacity: editorOpacity(data.value) });
            await composerStore.flush();
          } else if (action === "return") {
            const target = data.point?.onMain ? hitTest(data.point) : null;
            if (data.point && !target) { await reply(); return; }
            if (!await commitWorkspaceTransfer(state => attachDraftState(state, tabId, target || undefined))) throw new Error("收回草稿失败，请重试");
            sessions.delete(tabId);
            await closeEditor(label);
            return;
          } else if (action === "close-sent") {
            if (session.sentRevision !== session.revision) throw new Error("草稿已有新修改，已保留标签");
            if (!await commitWorkspaceTransfer(state => ({ ...state, detachedTabs: state.detachedTabs?.filter(entry => entry.tab.id !== tabId) }))) {
              throw new Error("关闭草稿失败，请重试");
            }
            sessions.delete(tabId);
            await closeEditor(label);
            return;
          } else if (action === "send") {
            const entry = detachedById(composerStore.state, tabId);
            if (!entry) throw new Error("草稿已关闭");
            if (session.sending) throw new Error("该草稿正在发送");
            const revision = session.revision;
            session.sending = true;
            void Promise.resolve().then(() => send({ ...entry.tab })).then(async sent => {
              if (!sent) throw new Error("没有要发送的内容");
              session.sentRevision = revision;
              await reply();
            }).catch(error => { void reply(String(error)).catch(() => undefined); }).finally(() => { session.sending = false; });
            return;
          }
          await reply();
        } catch (error) { await reply(String(error)); }
      });
    }),
    editorListen("desktop-editor-geometry", ({ tabId, label, payload }) => {
      if (sessions.get(tabId)?.label === label) enqueue(async () => {
        if (sessions.get(tabId)?.label === label) composerStore.setDetachedWindow(tabId, { window: payload });
      });
    }),
    editorListen("desktop-editor-lost", ({ tabId, label }) => enqueue(async () => {
      if (sessions.get(tabId)?.label !== label) return;
      sessions.delete(tabId);
      await commitWorkspaceTransfer(state => attachDraftState(state, tabId));
    })),
  ]);
  await composerStore.restore();
  for (const entry of composerStore.state.detachedTabs || []) enqueue(async () => {
    try { await openEditor(entry.tab, entry.window, true); }
    catch (error) {
      await commitWorkspaceTransfer(state => attachDraftState(state, entry.tab.id));
      throw error;
    }
  });
}

export function closeSentEditor(tabId: string) {
  const session = sessions.get(tabId);
  if (!session) return false;
  enqueue(async () => {
    if (!await commitWorkspaceTransfer(state => ({ ...state, detachedTabs: state.detachedTabs?.filter(entry => entry.tab.id !== tabId) }))) return;
    sessions.delete(tabId);
    await closeEditor(session.label);
  });
  return true;
}
