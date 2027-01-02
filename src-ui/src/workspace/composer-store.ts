/**
 * 输入框草稿工作区 store：把消息输入框改造成多分栏多草稿工作区。
 *
 * 每个标签是一条草稿（draft），携带 text 与 format（text|markdown）。
 * 每个分栏拥有独立草稿标签组与活动草稿；活动分栏的活动草稿为发送目标。
 * 草稿相关纯逻辑在 composer-core.js（可测试），本文件为响应式封装。
 */
import { reactive } from "vue";
import "./workspace-core.js";
import "./workspace-persistence.js";
import "./workspace-restore.js";
import "./workspace-drag.js";
import "./composer-core.js";

// @ts-ignore
const core = (globalThis as any).transferGenieWorkspaceCore;
// @ts-ignore
const ccore = (globalThis as any).transferGenieComposerCore;
// @ts-ignore
const persistence = (globalThis as any).transferGenieWorkspacePersistence;
// @ts-ignore
const restore = (globalThis as any).transferGenieWorkspaceRestore;

export type DraftFormat = "text" | "markdown";

export interface DraftTab {
  id: string;
  kind: string;
  title: string;
  sourceRef: string | null;
  text: string;
  format: DraftFormat;
  message: any | null;
  missing: boolean;
  collapsed?: boolean;
}

export interface DraftPane {
  id: string;
  tabs: DraftTab[];
  activeTabId: string | null;
}

export type ComposerLayoutNode =
  | { type: "pane"; paneId: string }
  | { type: "split"; direction: "horizontal" | "vertical"; children: ComposerLayoutNode[] };

export interface ComposerState {
  panes: DraftPane[];
  layout: string;
  paneOrder: string[];
  layoutTree: ComposerLayoutNode;
  activePaneId: string | null;
  detachedTabs?: DetachedDraft[];
}

export interface DetachedDraft {
  tab: DraftTab;
  backgroundOpacity?: number;
  window: { pinned: boolean; x?: number; y?: number; width?: number; height?: number };
}

const state = reactive<ComposerState>(ccore.createInitialComposer()) as ComposerState;
const tauriInvoke = (window as any).__TAURI__?.core?.invoke;
export const nativeWorkspace = Boolean((window as any).__TAURI_INTERNALS__?.metadata?.currentWindow && tauriInvoke);
export const workspaceStatus = reactive({ ready: !nativeWorkspace, error: "", transferring: false });
let revision = 0;
let saveTimer: ReturnType<typeof setTimeout> | undefined;
let writeQueue: Promise<unknown> = Promise.resolve();
let restorePromise: Promise<boolean> | undefined;

function saveSnapshot(next: ComposerState) {
  if (!nativeWorkspace) return Promise.resolve(persistence.saveImmediate(next));
  const snapshot = core.serialize(next);
  const saved = writeQueue.then(async () => {
    revision = await tauriInvoke("save_desktop_workspace", { revision, snapshot });
    workspaceStatus.error = "";
  });
  writeQueue = saved.catch(error => { workspaceStatus.error = String(error); });
  return saved;
}

function applyState(next: ComposerState) {
  const previousId = ccore.getActiveDraft(state)?.id || "";
  next.panes.forEach(core.normalizePaneVisibility);
  state.panes = next.panes;
  state.layout = next.layout;
  state.paneOrder = next.paneOrder;
  state.layoutTree = next.layoutTree;
  state.activePaneId = next.activePaneId;
  state.detachedTabs = next.detachedTabs || [];
  const currentId = ccore.getActiveDraft(state)?.id || "";
  (window as any).transferGeniePlugins?.setComposerDraft?.(currentId);
  if (previousId !== currentId) window.dispatchEvent(new CustomEvent("transfer-genie:active-draft", { detail: currentId }));
}

function commit(next: ComposerState) {
  if (workspaceStatus.transferring || !workspaceStatus.ready) return;
  applyState(next);
  if (!nativeWorkspace) {
    persistence.save(state);
    return;
  }
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => { void saveSnapshot(state).catch(() => undefined); }, 180);
}

export async function commitWorkspaceTransfer(transition: (current: ComposerState) => ComposerState) {
  if (!workspaceStatus.ready || workspaceStatus.transferring) return false;
  const next = transition(state);
  if (next === state) return false;
  workspaceStatus.transferring = true;
  clearTimeout(saveTimer);
  try {
    await saveSnapshot(next);
    applyState(next);
    return true;
  } catch {
    return false;
  } finally {
    workspaceStatus.transferring = false;
  }
}

export function detachDraftState(current: ComposerState, tabId: string, windowState: DetachedDraft["window"]) {
  return ccore.detachDraft(current, tabId, windowState, { format: getDefaultDraftFormat() }) as ComposerState;
}

export function attachDraftState(current: ComposerState, tabId: string, destination?: { paneId: string; anchorId?: string; after?: boolean; zone?: string }) {
  return core.attachTab(current, tabId, destination) as ComposerState;
}

function prepareRestoredState(restored: ComposerState) {
  ccore.restoreDraftSequence(restored);
  const first = restored.panes[0];
  if (!first) return { ...ccore.createInitialComposer(), detachedTabs: restored.detachedTabs } as ComposerState;
  if (first.tabs.length === 0) {
    const draft = ccore.createDraft({ format: getDefaultDraftFormat() });
    first.tabs.push(draft);
    first.activeTabId = draft.id;
  }
  return restored;
}

async function restoreWorkspace() {
  try {
    if (nativeWorkspace) {
      const saved = await tauriInvoke("get_desktop_workspace");
      if (saved) {
        const next = core.deserialize(saved.snapshot);
        if (!next) throw new Error("工作区快照无法读取");
        revision = saved.revision;
        applyState(prepareRestoredState(next));
        workspaceStatus.ready = true;
        return true;
      }
    }
    const { state: restored, hadSavedState } = await restore.restoreAsync(() => true);
    const next = prepareRestoredState(restored);
    if (nativeWorkspace) await saveSnapshot(next);
    else persistence.save(next);
    applyState(next);
    workspaceStatus.ready = true;
    workspaceStatus.error = "";
    return hadSavedState;
  } catch (error) {
    workspaceStatus.error = String(error);
    return false;
  }
}


function activePaneId(): string {
  return state.activePaneId || state.panes[0]?.id || "";
}

function getDefaultDraftFormat(): DraftFormat {
  if (typeof window !== "undefined") {
    const vueStore = (window as any).transferGenieVue?.store;
    const defaultFormat = vueStore?.settingsForm?.defaultEditorFormat;
    if (defaultFormat === "markdown") return "markdown";
  }
  return "text";
}

// 内容保护确认：关闭非空草稿或收起布局丢弃其他分栏草稿前，要求用户确认。
let confirmer: (msg: string) => boolean = (msg: string) =>
  typeof window !== "undefined" && typeof window.confirm === "function" ? window.confirm(msg) : true;


export function setConfirmer(fn: (msg: string) => boolean) {
  confirmer = fn;
}

export const composerStore = {
  state,
  get activePane(): DraftPane | null {
    return state.panes.find((p) => p.id === state.activePaneId) || state.panes[0] || null;
  },
  get activeDraft(): DraftTab | null {
    return ccore.getActiveDraft(state) as DraftTab | null;
  },

  addDraft(paneId?: string): string | undefined {
    const targetId = paneId || activePaneId();
    if (!targetId) return;
    const { state: next, draftId } = ccore.addDraft(state, targetId, { format: getDefaultDraftFormat() });
    commit(next);
    return draftId;
  },
  switchDraft(paneId: string, tabId: string) { commit(core.setActiveTabById(state, paneId, tabId)); },
  setActivePane(paneId: string) { commit(core.setActivePane(state, paneId)); },
  getDraft(tabId: string): DraftTab | null {
    return state.panes.flatMap((p) => p.tabs).find((t) => t.id === tabId)
      || state.detachedTabs?.find((entry) => entry.tab.id === tabId)?.tab || null;
  },
  setDetachedWindow(tabId: string, changes: Partial<Pick<DetachedDraft, "window" | "backgroundOpacity">>) {
    commit({ ...state, detachedTabs: state.detachedTabs?.map(entry => entry.tab.id === tabId ? { ...entry, ...changes } : entry) });
  },
  renameDraft(tabId: string, title: string) { commit(core.renameTab(state, tabId, title)); },
  collapseDraft(tabId: string) { commit(core.collapseTab(state, tabId)); },
  collapseOtherDrafts(paneId: string, tabId: string) { commit(core.collapseOtherTabs(state, paneId, tabId)); },
  expandAllDrafts(paneId: string) { commit(core.expandAllTabs(state, paneId)); },
  moveDraftBefore(tabId: string, paneId: string, beforeTabId: string | null) {
    commit(core.moveTabBefore(state, tabId, paneId, beforeTabId));
  },
  setDraftText(tabId: string, text: string) { commit(ccore.setDraftText(state, tabId, text)); },
  setDraftFormat(tabId: string, format: DraftFormat) { commit(ccore.setDraftFormat(state, tabId, format)); },
  clearWorkspaceConfirmed() {
    ccore.resetSeq();
    commit({ ...ccore.createInitialComposer({ format: getDefaultDraftFormat() }), detachedTabs: state.detachedTabs });
  },
  isDraftNonEmpty(tabId: string) {
    const found = state.panes.flatMap((p) => p.tabs).find((t) => t.id === tabId);
    return ccore.isDraftNonEmpty(found);
  },
  countNonEmptyInPane(paneId: string) {
    return ccore.countNonEmpty(ccore.tabsInPane(state, paneId));
  },
  countNonEmptyOthersInPane(paneId: string, keepTabId: string) {
    return ccore.countNonEmpty(ccore.tabsInPane(state, paneId).filter((t: any) => t.id !== keepTabId));
  },
  countNonEmptyRightInPane(paneId: string, tabId: string) {
    const tabs = ccore.tabsInPane(state, paneId);
    const idx = tabs.findIndex((t: any) => t.id === tabId);
    return ccore.countNonEmpty(idx >= 0 ? tabs.slice(idx + 1) : []);
  },
  countNonEmptyLeftInPane(paneId: string, tabId: string) {
    const tabs = ccore.tabsInPane(state, paneId);
    const idx = tabs.findIndex((t: any) => t.id === tabId);
    return ccore.countNonEmpty(idx >= 0 ? tabs.slice(0, idx) : []);
  },
  removeDraftConfirmed(tabId: string) {
    commit(ccore.closeDraftWithBlankFallback(state, tabId, { format: getDefaultDraftFormat() }));
  },
  closeOthersInPaneConfirmed(paneId: string, keepTabId: string) { commit(ccore.closeOtherTabsInPane(state, paneId, keepTabId)); },
  closeAllInPaneConfirmed(paneId: string) {
    commit(ccore.closeAllTabsInPane(state, paneId, { format: getDefaultDraftFormat() }));
  },
  closeRightInPaneConfirmed(paneId: string, tabId: string) { commit(ccore.closeTabsRightOf(state, paneId, tabId)); },
  closeLeftInPaneConfirmed(paneId: string, tabId: string) { commit(ccore.closeTabsLeftOf(state, paneId, tabId)); },
  removeDraft(tabId: string) {
    const found = state.panes.flatMap((p) => p.tabs).find((t) => t.id === tabId);
    if (found && ccore.isDraftNonEmpty(found)) {
      if (!confirmer("该草稿有内容，关闭后会丢失。确认关闭？")) return;
    }
    this.removeDraftConfirmed(tabId);
  },
  closeOthersInPane(paneId: string, keepTabId: string) {
    const tabs = ccore.tabsInPane(state, paneId);
    const toClose = tabs.filter((t: any) => t.id !== keepTabId);
    const nonEmpty = ccore.countNonEmpty(toClose);
    if (toClose.length > 0 && nonEmpty > 0) {
      if (!confirmer("将关闭其他 " + toClose.length + " 条草稿（含 " + nonEmpty + " 条非空）。确认？")) return;
    }
    this.closeOthersInPaneConfirmed(paneId, keepTabId);
  },
  closeAllInPane(paneId: string) {
    const tabs = ccore.tabsInPane(state, paneId);
    const nonEmpty = ccore.countNonEmpty(tabs);
    if (tabs.length > 0 && nonEmpty > 0) {
      if (!confirmer("将关闭本栏全部 " + tabs.length + " 条草稿（含 " + nonEmpty + " 条非空）。确认？")) return;
    }
    this.closeAllInPaneConfirmed(paneId);
  },
  closeRightInPane(paneId: string, tabId: string) {
    const tabs = ccore.tabsInPane(state, paneId);
    const idx = tabs.findIndex((t: any) => t.id === tabId);
    const toClose = idx >= 0 ? tabs.slice(idx + 1) : [];
    const nonEmpty = ccore.countNonEmpty(toClose);
    if (toClose.length > 0 && nonEmpty > 0) {
      if (!confirmer("将关闭右侧 " + toClose.length + " 条草稿（含 " + nonEmpty + " 条非空）。确认？")) return;
    }
    this.closeRightInPaneConfirmed(paneId, tabId);
  },
  closeLeftInPane(paneId: string, tabId: string) {
    const tabs = ccore.tabsInPane(state, paneId);
    const idx = tabs.findIndex((t: any) => t.id === tabId);
    const toClose = idx >= 0 ? tabs.slice(0, idx) : [];
    const nonEmpty = ccore.countNonEmpty(toClose);
    if (toClose.length > 0 && nonEmpty > 0) {
      if (!confirmer("将关闭左侧 " + toClose.length + " 条草稿（含 " + nonEmpty + " 条非空）。确认？")) return;
    }
    this.closeLeftInPaneConfirmed(paneId, tabId);
  },
  moveDraft(tabId: string, targetPaneId: string, insertIndex?: number) {
    commit(core.moveTab(state, tabId, targetPaneId, insertIndex == null ? {} : { insertIndex }));
  },
  dockTab(tabId: string, targetPaneId: string, zone: string) {
    const found = state.panes.flatMap((p) => p.tabs).find((t) => t.id === tabId);
    if (!found) return;
    const payload = core.createDragPayload({
      kind: "tab", sourceId: tabId, contentKind: found.kind,
      sourceRef: found.sourceRef, title: found.title, message: found.message,
    });
    commit(core.dockToPane(state, payload, targetPaneId, zone));
  },
  splitTab(tabId: string, zone: string) {
    const sourcePane = state.panes.find((pane) => pane.tabs.some((tab) => tab.id === tabId));
    const targetPaneId = sourcePane?.id || state.activePaneId || state.panes[0]?.id || "";
    if (!targetPaneId) return;
    commit(core.copyTabToZone(state, tabId, targetPaneId, zone) as ComposerState);
  },
  splitHorizontal() {
    const active = this.activeDraft;
    if (active?.id) {
      this.splitTab(active.id, "right");
      return;
    }
    commit(core.splitHorizontal(state));
  },
  splitVertical() {
    const active = this.activeDraft;
    if (active?.id) {
      this.splitTab(active.id, "bottom");
      return;
    }
    commit(core.splitVertical(state));
  },
  getCollapseLossCount(keepPaneId?: string) {
    const keep = keepPaneId || state.activePaneId || state.panes[0]?.id || "";
    return ccore.nonEmptyTabsOutsidePane(state, keep);
  },
  collapseConfirmed(keepPaneId?: string) {
    const keep = keepPaneId || state.activePaneId || state.panes[0]?.id || "";
    commit(core.collapseToSingle(state, keep));
  },
  collapse(keepPaneId?: string) {
    const keep = keepPaneId || state.activePaneId || state.panes[0]?.id || "";
    const losing = ccore.nonEmptyTabsOutsidePane(state, keep);
    if (losing > 0) {
      if (!confirmer("收起为单栏会丢弃其他分栏中的 " + losing + " 条草稿。确认收起？")) return;
    }
    this.collapseConfirmed(keep);
  },

  dockMessageAsDraft(message: any, targetPaneId: string, zone: string) {
    const { state: next } = ccore.dockMessageAsDraft(state, message, targetPaneId, zone);
    commit(next);
  },

  getActiveDraft() {
    const d = this.activeDraft;
    if (!d) return null;
    return { text: d.text, format: d.format, id: d.id, sourceRef: d.sourceRef };
  },
  clearActiveDraftAfterSend() { commit(ccore.clearActiveDraftAfterSend(state)); },

  restore() {
    restorePromise ||= restoreWorkspace().finally(() => {
      if (!workspaceStatus.ready) restorePromise = undefined;
    });
    return restorePromise;
  },
  flush() {
    clearTimeout(saveTimer);
    if (workspaceStatus.ready && !workspaceStatus.transferring) return saveSnapshot(state);
    return writeQueue;
  },
};

export function useComposerStore() { return composerStore; }
