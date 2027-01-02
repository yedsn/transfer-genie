<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import Sortable, { type MoveEvent, type SortableEvent } from "sortablejs";
import { composerStore, workspaceStatus } from "./composer-store";
import { canDetach, captureWindowDrag, closeSentEditor, detachDesktopDraft, incomingDrop, installDetachedEditors, type DragPoint } from "./detached-controller";
import DraftEditor from "./DraftEditor.vue";
import WorkspaceLayoutNode from "./WorkspaceLayoutNode.vue";
import "./tab-name-ai.js";

const state = composerStore.state;
const mainEl = ref<HTMLElement | null>(null);
const hoverZone = ref<Record<string, string>>({});
const tabSortables = new Map<string, Sortable>();
const collapsedMenu = ref<{ paneId: string; left: number; top: number; maxHeight: number } | null>(null);
const collapsedMenuEl = ref<HTMLElement | null>(null);
let collapsedMenuTrigger: HTMLElement | null = null;
function visibleTabs(paneId: string) {
  return (paneById(paneId)?.tabs || []).filter((tab) => !tab.collapsed);
}
function collapsedTabs(paneId: string) {
  return (paneById(paneId)?.tabs || []).filter((tab) => tab.collapsed);
}
function closeCollapsedMenu(restoreFocus = false) {
  collapsedMenu.value = null;
  if (restoreFocus) collapsedMenuTrigger?.focus();
  collapsedMenuTrigger = null;
}
async function toggleCollapsedMenu(event: MouseEvent, paneId: string) {
  if (collapsedMenu.value?.paneId === paneId) {
    closeCollapsedMenu(true);
    return;
  }
  closeCtxMenu();
  collapsedMenuTrigger = event.currentTarget as HTMLElement;
  const rect = collapsedMenuTrigger.getBoundingClientRect();
  const width = Math.min(260, window.innerWidth - 16);
  const height = Math.min(300, collapsedTabs(paneId).length * 32 + 68);
  const below = window.innerHeight - rect.bottom - 12;
  const above = rect.top - 12;
  const useAbove = below < height && above > below;
  const maxHeight = Math.min(height, useAbove ? above : below);
  collapsedMenu.value = {
    paneId,
    left: Math.max(8, Math.min(rect.right - width, window.innerWidth - width - 8)),
    top: useAbove ? rect.top - maxHeight - 6 : rect.bottom + 6,
    maxHeight,
  };
  await nextTick();
  collapsedMenuEl.value?.querySelector<HTMLButtonElement>("button")?.focus();
}
async function restoreCollapsedTab(tabId?: string) {
  const paneId = collapsedMenu.value?.paneId;
  if (!paneId) return;
  if (tabId) switchDraft(paneId, tabId);
  else composerStore.expandAllDrafts(paneId);
  closeCollapsedMenu();
  await nextTick();
  const pane = Array.from(mainEl.value?.querySelectorAll<HTMLElement>(".cw-pane") || [])
    .find((element) => element.dataset.paneId === paneId);
  const active = pane?.querySelector<HTMLElement>(".cw-tab.is-active");
  active?.scrollIntoView({ block: "nearest", inline: "nearest" });
  active?.focus({ preventScroll: true });
}
function onCollapsedMenuPointerDown(event: PointerEvent) {
  if (!collapsedMenu.value) return;
  const target = event.target as Node;
  if (!collapsedMenuEl.value?.contains(target) && !collapsedMenuTrigger?.contains(target)) closeCollapsedMenu();
}
function onCollapsedMenuKeydown(event: KeyboardEvent) {
  if (!collapsedMenu.value) return;
  if (event.key === "Escape") {
    event.preventDefault();
    event.stopPropagation();
    closeCollapsedMenu(true);
  } else if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
    const buttons = Array.from(collapsedMenuEl.value?.querySelectorAll<HTMLButtonElement>("button") || []);
    if (!buttons.length) return;
    event.preventDefault();
    const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1
      : (index + (event.key === "ArrowUp" ? -1 : 1) + buttons.length) % buttons.length;
    buttons[next].focus();
  }
}
function onCollapsedMenuFocusOut(event: FocusEvent) {
  const target = event.relatedTarget as Node | null;
  if (!collapsedMenuEl.value?.contains(target) && !collapsedMenuTrigger?.contains(target)) closeCollapsedMenu();
}
function closeCollapsedMenuOnResize() { closeCollapsedMenu(); }
watch(() => collapsedMenu.value ? collapsedTabs(collapsedMenu.value.paneId).length : 0, (count) => {
  if (!count) closeCollapsedMenu();
});
let sortableDrag: {
  tabId: string;
  sourcePaneId: string;
  sourceIndex: number;
  target: { kind: "tabs"; paneId: string } | { kind: "pane"; paneId: string; zone: string } | null;
} | null = null;
let cancelNativeDrag: (() => void) | undefined;

function hitTestDetached(point: DragPoint) {
  if (!point.onMain || !document.hasFocus() && document.hidden) return null;
  const target = document.elementFromPoint(point.clientX, point.clientY);
  const pane = target?.closest<HTMLElement>(".cw-pane[data-pane-id]");
  const paneId = pane?.dataset.paneId;
  if (!pane || !paneId) return null;
  const tab = target?.closest<HTMLElement>(".cw-tab[data-tab-id]");
  if (tab?.dataset.tabId) {
    const rect = tab.getBoundingClientRect();
    return { paneId, anchorId: tab.dataset.tabId, after: point.clientX >= rect.left + rect.width / 2 };
  }
  if (target?.closest(".cw-tab-bar")) return { paneId };
  const zone = (window as any).transferGenieWorkspaceDrag.detectDropZoneFromRects(
    { x: point.clientX, y: point.clientY }, pane.getBoundingClientRect(), null,
  );
  return { paneId, zone };
}
const destructivePrompt = ref<{ title: string; body: string; action: () => void } | null>(null);
const sentDraftPrompts = ref<{ id: string; text: string; format: string }[]>([]);
const sentDraftPromptEl = ref<HTMLElement | null>(null);
const sentDraftPrompt = computed(() => sentDraftPrompts.value[0] || null);
const sentDraftCountdown = ref(5);
let sentDraftCountdownTimer: number | null = null;
const sentDraftTitle = computed(() => {
  const draft = sentDraftPrompt.value && composerStore.getDraft(sentDraftPrompt.value.id);
  return draft ? draftTitle(draft) : "";
});
const sentDraftChanged = computed(() => {
  const prompt = sentDraftPrompt.value;
  const draft = prompt && composerStore.getDraft(prompt.id);
  return !!(prompt && draft && (draft.text !== prompt.text || draft.format !== prompt.format));
});
const renameInputEl = ref<HTMLInputElement | null>(null);
const renameDialog = ref<{ tabId: string; title: string; aiBusy: boolean } | null>(null);
const tabNameAi = (globalThis as any).transferGenieTabNameAi;
const tabNameAiSession = tabNameAi.createRequestSession();

const canSplitH = computed(() => !!state.activePaneId);
const canSplitV = computed(() => !!state.activePaneId);
const canCollapse = computed(() => state.panes.length > 1);
function paneById(paneId: string) {
  return state.panes.find((pane) => pane.id === paneId) || null;
}
function draftTitle(tab: any) {
  if (tab.title) return tab.title;
  const preview = (tab.text || "").replace(/\n/g, " ").trim();
  return preview ? preview.slice(0, 16) : "空草稿";
}
function activeTabOf(pane: any) {
  if (!pane.activeTabId) return pane.tabs[0] || null;
  return pane.tabs.find((t: any) => t.id === pane.activeTabId) || pane.tabs[0] || null;
}
function editorKey(pane: any) {
  const t = activeTabOf(pane);
  return t ? pane.id + "::" + t.id : pane.id + "::empty";
}

function addDraft(paneId: string) { composerStore.addDraft(paneId); }
function switchDraft(paneId: string, tabId: string) { composerStore.switchDraft(paneId, tabId); }
function promptCloseSentDraft(draft: { id: string; text: string; format: string }) {
  if (composerStore.getDraft(draft.id)) sentDraftPrompts.value.push(draft);
}
function stopSentDraftCountdown() {
  if (sentDraftCountdownTimer !== null) {
    window.clearInterval(sentDraftCountdownTimer);
    sentDraftCountdownTimer = null;
  }
}
function keepSentDraft() {
  stopSentDraftCountdown();
  sentDraftPrompts.value.shift();
}
function closeSentDraft(exitFullscreen = false) {
  stopSentDraftCountdown();
  const prompt = sentDraftPrompt.value;
  if (prompt && composerStore.getDraft(prompt.id)) {
    if (!closeSentEditor(prompt.id)) composerStore.removeDraftConfirmed(prompt.id);
    else keepSentDraft();
  }
  else keepSentDraft();
  if (exitFullscreen) (window as any).transferGenieLegacyFullscreen?.exit?.();
}
function handleSentDraftKeydown(event: KeyboardEvent) {
  if (event.isComposing || (event.key !== "Enter" && event.key !== "Escape")) return;
  event.preventDefault();
  event.stopPropagation();
  if (event.repeat) return;
  if (event.key === "Enter") closeSentDraft(true);
  else keepSentDraft();
}
watch(() => state.panes.flatMap((pane) => pane.tabs.map((tab) => tab.id)).join("|"), () => {
  sentDraftPrompts.value = sentDraftPrompts.value.filter((prompt) => !!composerStore.getDraft(prompt.id));
});
watch(sentDraftPrompt, async (prompt) => {
  stopSentDraftCountdown();
  if (!prompt) return;
  sentDraftCountdown.value = 5;
  sentDraftCountdownTimer = window.setInterval(() => {
    sentDraftCountdown.value -= 1;
    if (sentDraftCountdown.value <= 0) closeSentDraft();
  }, 1000);
  await nextTick();
  sentDraftPromptEl.value?.focus();
});
function requestDestructiveAction(title: string, body: string, action: () => void) {
  destructivePrompt.value = { title, body, action };
}

function confirmDestructiveAction() {
  const prompt = destructivePrompt.value;
  destructivePrompt.value = null;
  if (prompt) prompt.action();
}

function cancelDestructiveAction() {
  destructivePrompt.value = null;
}

function clearWorkspace() {
  const nonEmpty = state.panes.reduce((sum: number, pane: any) => {
    return sum + pane.tabs.filter((tab: any) => (tab.text || "").trim().length > 0).length;
  }, 0);
  const body = nonEmpty > 0
    ? "将清空全部草稿，其中 " + nonEmpty + " 条有内容。清空后草稿编号会从 1 重新开始。"
    : "将清空全部草稿，并把草稿编号从 1 重新开始。";
  requestDestructiveAction("确认清空草稿", body, () => composerStore.clearWorkspaceConfirmed());
}

function removeDraft(tabId: string) {
  if (composerStore.isDraftNonEmpty(tabId)) {
    requestDestructiveAction("确认关闭草稿", "该草稿有内容，关闭后会丢失。", () => composerStore.removeDraftConfirmed(tabId));
    return;
  }
  composerStore.removeDraftConfirmed(tabId);
}


const ctxMenu = ref<{ x: number; y: number; tabId: string; paneId: string } | null>(null);
function onTabContextMenu(event: MouseEvent, tab: any, paneId: string) {
  event.preventDefault();
  closeCollapsedMenu();
  ctxMenu.value = { x: event.clientX, y: event.clientY, tabId: tab.id, paneId };
}
function closeCtxMenu() { ctxMenu.value = null; }
function aiSettings() {
  return (window as any).transferGenieVue?.store?.settingsForm || {};
}
function closeRenameDialog() {
  tabNameAiSession.cancel();
  renameDialog.value = null;
}
function saveRename(title?: string) {
  const dialog = renameDialog.value;
  const normalized = String(title ?? dialog?.title ?? "").trim();
  if (!dialog || !normalized) return;
  composerStore.renameDraft(dialog.tabId, normalized);
  closeRenameDialog();
}
async function openRenameDialog(tabId: string) {
  const draft = composerStore.getDraft(tabId);
  if (!draft) return;
  tabNameAiSession.cancel();
  renameDialog.value = {
    tabId,
    title: draftTitle(draft),
    aiBusy: false,
  };
  await nextTick();
  renameInputEl.value?.focus();
  renameInputEl.value?.select();
}
async function generateRenameSuggestion() {
  const dialog = renameDialog.value;
  if (!dialog || dialog.aiBusy) return;
  const draft = composerStore.getDraft(dialog.tabId);
  if (!draft) return;
  const availability = tabNameAi.availability(draft, aiSettings());
  if (!availability.available) return;

  dialog.aiBusy = true;
  tabNameAiSession.cancel();
  const requestId = tabNameAiSession.begin();
  const tabId = dialog.tabId;
  const api = (window as any).transferGenieApi;
  const tauriInvoke = (window as any).__TAURI__?.core?.invoke || (window as any).__TAURI__?.invoke;
  const result = await tabNameAi.generate(draft, aiSettings(), api?.ai?.processText
    ? (request: any) => api.ai.processText(request)
    : tauriInvoke
      ? (request: any) => tauriInvoke("process_text_with_ai", { request })
      : null);
  if (!tabNameAiSession.isCurrent(requestId) || renameDialog.value?.tabId !== tabId) return;
  renameDialog.value.aiBusy = false;
  if (result.status === "ready" && result.suggestion) renameDialog.value.title = result.suggestion;
}
function ctxAction(action: string) {
  const m = ctxMenu.value;
  if (!m) return;
  const { tabId, paneId } = m;
  ctxMenu.value = null;
  switch (action) {
    case "collapse":
      composerStore.collapseDraft(tabId);
      break;
    case "collapseOthers":
      composerStore.collapseOtherDrafts(paneId, tabId);
      break;
    case "rename":
      openRenameDialog(tabId);
      break;
    case "detach":
      if (canDetach) detachDesktopDraft(tabId);
      break;
    case "splitRight":
      composerStore.splitTab(tabId, "right");
      break;
    case "splitLeft":
      composerStore.splitTab(tabId, "left");
      break;
    case "splitTop":
      composerStore.splitTab(tabId, "top");
      break;
    case "splitBottom":
      composerStore.splitTab(tabId, "bottom");
      break;
    case "close":
      removeDraft(tabId);
      break;
    case "closeOthers": {
      const nonEmpty = composerStore.countNonEmptyOthersInPane(paneId, tabId);
      const run = () => composerStore.closeOthersInPaneConfirmed(paneId, tabId);
      if (nonEmpty > 0) requestDestructiveAction("确认关闭其他草稿", "将关闭其他草稿，其中 " + nonEmpty + " 条有内容。", run);
      else run();
      break;
    }
    case "closeRight": {
      const nonEmpty = composerStore.countNonEmptyRightInPane(paneId, tabId);
      const run = () => composerStore.closeRightInPaneConfirmed(paneId, tabId);
      if (nonEmpty > 0) requestDestructiveAction("确认关闭右侧草稿", "将关闭右侧草稿，其中 " + nonEmpty + " 条有内容。", run);
      else run();
      break;
    }
    case "closeLeft": {
      const nonEmpty = composerStore.countNonEmptyLeftInPane(paneId, tabId);
      const run = () => composerStore.closeLeftInPaneConfirmed(paneId, tabId);
      if (nonEmpty > 0) requestDestructiveAction("确认关闭左侧草稿", "将关闭左侧草稿，其中 " + nonEmpty + " 条有内容。", run);
      else run();
      break;
    }
    case "closeAll": {
      const nonEmpty = composerStore.countNonEmptyInPane(paneId);
      const run = () => composerStore.closeAllInPaneConfirmed(paneId);
      if (nonEmpty > 0) requestDestructiveAction("确认关闭全部草稿", "将关闭本栏全部草稿，其中 " + nonEmpty + " 条有内容。", run);
      else run();
      break;
    }
  }
}
function onPaneDragOver(event: DragEvent, paneId: string) {
  const drag = (window as any).transferGenieWorkspaceDrag;
  const ctx = (window as any).transferGenieComposerDragCtx;
  if (!ctx || !ctx.payload) return;
  if (ctx.payload.kind === "tab" && (event.target as HTMLElement | null)?.closest(".cw-tabs-list")) {
    hoverZone.value[paneId] = "";
    return;
  }
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = ctx.payload.kind === "message" ? "copy" : "move";
  const paneEl = (event.currentTarget as HTMLElement);
  const zone = drag.detectDropZone(event, paneEl, mainEl.value);
  hoverZone.value[paneId] = zone === "detach" ? "" : zone;
}
function onPaneDragLeave(paneId: string, event: DragEvent) {
  const paneEl = (event.currentTarget as HTMLElement);
  if (!paneEl.contains(event.relatedTarget as Node)) {
    hoverZone.value[paneId] = "";
  }
}
function onPaneDrop(event: DragEvent, paneId: string) {
  const ctx = (window as any).transferGenieComposerDragCtx;
  if (!ctx || !ctx.payload) return;
  // SortableJS fallback 拖动统一在 onSortableEnd 提交，避免原生 drop 路径重复处理。
  if (sortableDrag && ctx.payload.kind === "tab") {
    event.preventDefault();
    return;
  }
  if (ctx.payload.kind === "tab" && (event.target as HTMLElement | null)?.closest(".cw-tabs-list")) return;
  event.preventDefault();
  const drag = (window as any).transferGenieWorkspaceDrag;
  const paneEl = (event.currentTarget as HTMLElement);
  const zone = drag.detectDropZone(event, paneEl, mainEl.value);
  if (ctx.payload.kind === "message") {
    composerStore.dockMessageAsDraft(ctx.payload.message, paneId, zone);
  } else if (ctx.payload.kind === "tab" && ctx.payload.sourceId) {
    if (zone === "center") {
      composerStore.moveDraft(ctx.payload.sourceId, paneId);
    } else {
      composerStore.dockTab(ctx.payload.sourceId, paneId, zone);
    }
  }
  hoverZone.value[paneId] = "";
  ctx.payload = null;
}
function trackDesktopTabPointer(event: PointerEvent, tabId: string) {
  if (!canDetach || event.pointerType !== "mouse" || event.button !== 0 || (event.target as Element)?.closest(".cw-tab-close")) return;
  cancelNativeDrag?.();
  const startX = event.screenX;
  const startY = event.screenY;
  let moved = false;
  const move = (next: PointerEvent) => {
    moved ||= Math.hypot(next.screenX - startX, next.screenY - startY) >= 5;
  };
  window.addEventListener("pointermove", move, true);
  cancelNativeDrag = captureWindowDrag(point => {
    moved ||= point.outsideMain;
  }, point => {
    window.removeEventListener("pointermove", move, true);
    cancelNativeDrag = undefined;
    if (point?.outsideMain && (moved || sortableDrag?.tabId === tabId)) detachDesktopDraft(tabId, point);
    if (!point || point.outsideMain) {
      sortableDrag = null;
      hoverZone.value = {};
    }
  });
}

function onSortableStart(event: SortableEvent) {
  sortableDrag = null;
  const tabId = (event.item as HTMLElement).dataset.tabId || "";
  const paneId = (event.from as HTMLElement).dataset.paneId || "";
  const sourceIndex = event.oldIndex;
  const tab = composerStore.getDraft(tabId);
  if (!tab || !paneId || sourceIndex == null) return;
  sortableDrag = { tabId, sourcePaneId: paneId, sourceIndex, target: null };
  const ctx = (window as any).transferGenieComposerDragCtx;
  const drag = (window as any).transferGenieWorkspaceDrag;
  ctx.payload = drag.createTabDragPayload(tab, paneId);
  const originalEvent = (event as SortableEvent & { originalEvent?: DragEvent }).originalEvent;
  if (originalEvent?.dataTransfer) {
    originalEvent.dataTransfer.setData("text/plain", tab.id);
    originalEvent.dataTransfer.effectAllowed = "move";
  }
}
function onSortableMove(event: MoveEvent) {
  if (!sortableDrag) return true;
  const paneId = (event.to as HTMLElement).dataset.paneId || "";
  sortableDrag.target = paneId ? { kind: "tabs", paneId } : null;
  hoverZone.value = {};
  return true;
}
function onSortableEnd(event: SortableEvent) {
  const ctx = (window as any).transferGenieComposerDragCtx;
  const dragSession = sortableDrag;
  // 先关闭会话再提交状态，防止布局重渲染期间其他 drop/end 入口重复处理同一标签。
  sortableDrag = null;
  ctx.payload = null;
  hoverZone.value = {};
  if (dragSession?.target?.kind === "pane") {
    const { paneId, zone } = dragSession.target;
    if (zone === "center") composerStore.moveDraft(dragSession.tabId, paneId);
    else composerStore.dockTab(dragSession.tabId, paneId, zone);
  } else if (dragSession?.target?.kind === "tabs" && event.oldIndex != null && event.newIndex != null) {
    const targetPaneId = dragSession.target.paneId;
    if (dragSession.sourcePaneId !== targetPaneId || event.oldIndex !== event.newIndex) {
      const nextTab = (event.item as HTMLElement).nextElementSibling as HTMLElement | null;
      composerStore.moveDraftBefore(dragSession.tabId, targetPaneId, nextTab?.dataset.tabId || null);
    }
  }
  nextTick(() => {
    document.querySelectorAll("body > .cw-tab-sortable-fallback").forEach((element) => element.remove());
  });
}
function trackSortablePaneTarget(event: MouseEvent) {
  if (!sortableDrag) return;
  const target = document.elementFromPoint(event.clientX, event.clientY) as HTMLElement | null;
  const tabsList = target?.closest<HTMLElement>(".cw-tabs-list[data-pane-id]");
  if (tabsList) {
    const paneId = tabsList.dataset.paneId || "";
    sortableDrag.target = paneId ? { kind: "tabs", paneId } : null;
    hoverZone.value = {};
    return;
  }
  if (!target) {
    sortableDrag.target = null;
    hoverZone.value = {};
    return;
  }
  const paneElement = target.closest<HTMLElement>(".cw-pane[data-pane-id]");
  const paneId = paneElement?.dataset.paneId || "";
  if (!paneElement || !paneId) {
    sortableDrag.target = null;
    hoverZone.value = {};
    return;
  }
  const drag = (window as any).transferGenieWorkspaceDrag;
  const zone = drag.detectDropZone(event, paneElement, mainEl.value);
  sortableDrag.target = { kind: "pane", paneId, zone };
  hoverZone.value = { [paneId]: zone };
}
function syncTabSortables() {
  const root = mainEl.value;
  if (!root) return;
  const activePaneIds = new Set<string>();
  root.querySelectorAll<HTMLElement>(".cw-tabs-list[data-pane-id]").forEach((element) => {
    const paneId = element.dataset.paneId || "";
    if (!paneId) return;
    activePaneIds.add(paneId);
    const existing = tabSortables.get(paneId);
    if (existing?.el === element) return;
    existing?.destroy();
    tabSortables.set(paneId, Sortable.create(element, {
      group: "transfer-genie-editor-tabs",
      dataIdAttr: "data-tab-id",
      direction: "horizontal",
      draggable: ".cw-tab",
      filter: ".cw-tab-close",
      preventOnFilter: false,
      animation: 120,
      easing: "cubic-bezier(0.2, 0, 0, 1)",
      swapThreshold: 0.55,
      invertSwap: false,
      forceFallback: true,
      fallbackOnBody: true,
      fallbackTolerance: 4,
      fallbackClass: "cw-tab-sortable-fallback",
      ghostClass: "cw-tab-sortable-ghost",
      chosenClass: "cw-tab-sortable-chosen",
      dragClass: "cw-tab-sortable-drag",
      emptyInsertThreshold: 24,
      scroll: true,
      scrollSensitivity: 48,
      scrollSpeed: 14,
      onStart: onSortableStart,
      onMove: onSortableMove,
      onEnd: onSortableEnd,
    }));
    element.dataset.sortableReady = "true";
  });
  tabSortables.forEach((sortable, paneId) => {
    if (!activePaneIds.has(paneId)) {
      delete sortable.el.dataset.sortableReady;
      sortable.destroy();
      tabSortables.delete(paneId);
    }
  });
}

function requestCollapseToSingle() {
  const keep = state.activePaneId || state.panes[0]?.id || "";
  const losing = composerStore.getCollapseLossCount(keep);
  if (losing > 0) {
    requestDestructiveAction("确认收起为单栏", "收起后会丢弃其他分栏中的 " + losing + " 条草稿。", () => composerStore.collapseConfirmed(keep));
    return;
  }
  composerStore.collapseConfirmed(keep);
}

function closeDestructivePromptOnLayoutChange() {
  if (!destructivePrompt.value) return;
  cancelDestructiveAction();
}
// R5: 放大输入框 —— 合并到工具栏，调用 legacy setComposerFullscreen
const isFullscreen = ref(false);
function readFullscreenState() {
  const legacy = (window as any).transferGenieLegacyFullscreen;
  if (legacy && typeof legacy.get === "function") return !!legacy.get();
  return document.documentElement.classList.contains("composer-fullscreen-active") || document.body.classList.contains("composer-fullscreen-active");
}

function toggleFullscreen() {
  const legacy = (window as any).transferGenieLegacyFullscreen;
  const next = !readFullscreenState();
  if (legacy && typeof legacy.set === "function") legacy.set(next);
  isFullscreen.value = readFullscreenState();
}

// 双击工具栏空白区域快速切换全屏；落在按钮上时放行按钮自身行为
function onToolbarDblClick(event: MouseEvent) {
  const target = event.target as HTMLElement | null;
  if (target && target.closest("button")) return;
  toggleFullscreen();
}

function syncFullscreenState(event?: Event) {
  const custom = event as CustomEvent<{ enabled?: boolean }>;
  if (custom?.detail && typeof custom.detail.enabled === "boolean") {
    isFullscreen.value = custom.detail.enabled;
    return;
  }
  isFullscreen.value = readFullscreenState();
}

function globalDragEnd() {
  const ctx = (window as any).transferGenieComposerDragCtx;
  if (ctx) ctx.payload = null;
  hoverZone.value = {};
}

let dragEndHandler: ((e: DragEvent) => void) | null = null;
onMounted(() => {
  (window as any).transferGenieComposerDragCtx = { payload: null };
  dragEndHandler = globalDragEnd;
  window.addEventListener("dragend", globalDragEnd as any, true);
  window.addEventListener("mousemove", trackSortablePaneTarget, true);
  window.addEventListener("transfer-genie:composer-fullscreen-change", syncFullscreenState as EventListener);
  window.addEventListener("resize", closeDestructivePromptOnLayoutChange);
  window.addEventListener("resize", closeCollapsedMenuOnResize);
  window.addEventListener("pointerdown", onCollapsedMenuPointerDown, true);
  window.addEventListener("keydown", onCollapsedMenuKeydown, true);
  syncFullscreenState();
  composerStore.restore();
  void installDetachedEditors(hitTestDetached, draft => {
    const send = (window as any).transferGenieSendDetachedDraft;
    if (typeof send !== "function") throw new Error("发送器正在加载，请重试");
    return send(draft);
  }).catch(error => { workspaceStatus.error = String(error); });
  nextTick(syncTabSortables);
  const bridge = (window as any).transferGenieComposer || {};
  bridge._editorFocused = false;
  bridge.isActive = () => true;
  bridge.hasEditorFocus = () => !!bridge._editorFocused;
  bridge.getActiveDraft = () => composerStore.getActiveDraft();
  bridge.promptCloseSentDraft = promptCloseSentDraft;
  bridge.setActiveDraftFormat = (f: string) => {
    const d = composerStore.activeDraft;
    if (d) composerStore.setDraftFormat(d.id, f as any);
  };
  bridge.clearActiveDraftAfterSend = () => {
    composerStore.clearActiveDraftAfterSend();
    if (bridge._clearActive) bridge._clearActive();
  };
  bridge.getSendHotkey = () => (window as any).transferGenieSendHotkey ?? "enter";
  bridge.getShortcutsEnabled = () => (window as any).transferGenieShortcutsEnabled !== false;
  bridge.sendActiveDraft = () => {
    const send = (window as any).transferGenieSendActiveDraft;
    if (typeof send === "function") send();
  };
  bridge.focusActiveDraft = () => { if (bridge._focusActive) bridge._focusActive(); };
  bridge.setActiveDraftText = (text: string) => {
    const d = composerStore.activeDraft;
    if (d) composerStore.setDraftText(d.id, text);
    if (bridge._setActiveText) bridge._setActiveText(text || "");
  };
  bridge.setActiveDraftTextPreserveScroll = (text: string) => {
    const restoreScroll = bridge._captureActiveScroll?.();
    const d = composerStore.activeDraft;
    if (d) composerStore.setDraftText(d.id, text);
    if (bridge._setActiveText) bridge._setActiveText(text || "");
    if (typeof restoreScroll === "function") restoreScroll();
  };
  (window as any).transferGenieComposer = bridge;
});
watch(() => state.paneOrder.join("|"), async () => {
  await nextTick();
  syncTabSortables();
});
onUnmounted(() => {
  cancelNativeDrag?.();
  tabNameAiSession.cancel();
  stopSentDraftCountdown();
  if ((window as any).transferGenieComposer?.promptCloseSentDraft === promptCloseSentDraft) {
    delete (window as any).transferGenieComposer.promptCloseSentDraft;
  }
  if (dragEndHandler) window.removeEventListener("dragend", dragEndHandler as any, true);
  window.removeEventListener("mousemove", trackSortablePaneTarget, true);
  window.removeEventListener("transfer-genie:composer-fullscreen-change", syncFullscreenState as EventListener);
  window.removeEventListener("resize", closeDestructivePromptOnLayoutChange);
  window.removeEventListener("resize", closeCollapsedMenuOnResize);
  window.removeEventListener("pointerdown", onCollapsedMenuPointerDown, true);
  window.removeEventListener("keydown", onCollapsedMenuKeydown, true);
  tabSortables.forEach((sortable) => sortable.destroy());
  tabSortables.clear();
});

</script>

<template>
  <div class="composer-ws" ref="mainEl">
    <div v-if="workspaceStatus.error" role="alert" class="cw-ai-error">
      {{ workspaceStatus.error }}
      <button v-if="!workspaceStatus.ready" type="button" @click="composerStore.restore()">重新加载</button>
      <button v-else type="button" @click="composerStore.flush().catch(() => {})">重试保存</button>
    </div>
    <div v-else-if="!workspaceStatus.ready" role="status">正在加载草稿…</div>
    <div v-if="workspaceStatus.ready" class="composer-ws-toolbar" :inert="workspaceStatus.transferring" @dblclick="onToolbarDblClick" title="双击空白处可全屏 / 退出全屏">
      <div class="cw-toolbar-group">
        <button class="cw-btn cw-btn-icon" type="button" @click="composerStore.addDraft(state.activePaneId || state.panes[0]?.id)" title="新建草稿">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M12 5v14M5 12h14"/></svg>
          <span>草稿</span>
        </button>
        <button class="cw-btn cw-btn-icon" type="button" @click="clearWorkspace" title="清空草稿">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 6h18"/><path d="M8 6V4h8v2"/><path d="M19 6l-1 14H6L5 6"/><path d="M10 11v5M14 11v5"/></svg>
          <span>清空</span>
        </button>
      </div>
      <div class="cw-toolbar-divider" aria-hidden="true"></div>
      <div class="cw-toolbar-group">
        <button class="cw-btn cw-btn-icon" type="button" :disabled="!canSplitH" @click="composerStore.splitHorizontal()" title="横向分栏">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 5h18v14H3z"/><path d="M12 5v14"/></svg>
          <span>横分</span>
        </button>
        <button class="cw-btn cw-btn-icon" type="button" :disabled="!canSplitV" @click="composerStore.splitVertical()" title="纵向分栏">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 5h18v14H3z"/><path d="M3 12h18"/></svg>
          <span>纵分</span>
        </button>
        <button class="cw-btn cw-btn-icon" type="button" :disabled="!canCollapse" @click="requestCollapseToSingle" title="收起为单栏">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><rect x="4" y="4" width="16" height="16" rx="1"/></svg>
          <span>单栏</span>
        </button>
      </div>
      <div class="cw-toolbar-divider" aria-hidden="true"></div>
      <div class="cw-toolbar-group">
        <button class="cw-btn cw-btn-icon" type="button" @click="toggleFullscreen" :title="isFullscreen ? '退出全屏' : '全屏'">
          <svg v-if="!isFullscreen" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M8 3H5a2 2 0 0 0-2 2v3M21 8V5a2 2 0 0 0-2-2h-3M3 16v3a2 2 0 0 0 2 2h3M16 21h3a2 2 0 0 0 2-2v-3"/></svg>
          <svg v-else viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M8 3v3a2 2 0 0 1-2 2H3M21 8h-3a2 2 0 0 1-2-2V3M3 16h3a2 2 0 0 1 2 2v3M16 21v-3a2 2 0 0 1 2-2h3"/></svg>
          <span>{{ isFullscreen ? '退出全屏' : '全屏' }}</span>
        </button>
      </div>
      <span class="cw-info">{{ state.panes.length }} 栏 · {{ state.panes.reduce((n:number,p:any)=>n+p.tabs.length,0) }} 草稿</span>
    </div>

    <div v-if="sentDraftPrompt" ref="sentDraftPromptEl" class="cw-modal-backdrop cw-sent-backdrop" tabindex="-1" @keydown.capture="handleSentDraftKeydown">
      <div class="cw-modal cw-sent-dialog" role="dialog" aria-modal="true" aria-labelledby="cw-sent-title">
        <div class="cw-sent-header">
          <span class="cw-sent-icon" aria-hidden="true">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
              <circle cx="12" cy="12" r="8.25" />
              <path d="M12 7.5v5l3.25 1.75" />
            </svg>
          </span>
          <div id="cw-sent-title" class="cw-modal-title cw-sent-title">自动执行倒计时：{{ sentDraftCountdown }} 秒</div>
        </div>
        <div class="cw-modal-body cw-sent-body">
          发送完毕，即将关闭标签“{{ sentDraftTitle }}”。
          <span v-if="sentDraftChanged" class="cw-sent-warning">发送后标签内容已修改，关闭会丢失这些修改。</span>
        </div>
        <div class="cw-sent-progress" aria-hidden="true">
          <span :style="{ width: `${(sentDraftCountdown / 5) * 100}%` }"></span>
        </div>
        <div class="cw-modal-actions cw-sent-actions">
          <button class="cw-btn cw-sent-cancel" type="button" @click="keepSentDraft">取消</button>
          <button class="cw-btn cw-btn-danger cw-sent-confirm" type="button" @click="closeSentDraft(true)">确认</button>
        </div>
      </div>
    </div>

    <div v-if="destructivePrompt" class="cw-modal-backdrop" @click.self="cancelDestructiveAction">
      <div class="cw-modal">
        <div class="cw-modal-title">{{ destructivePrompt.title }}</div>
        <div class="cw-modal-body">{{ destructivePrompt.body }}</div>
        <div class="cw-modal-actions">
          <button class="cw-btn" type="button" @click="cancelDestructiveAction">取消</button>
          <button class="cw-btn cw-btn-danger" type="button" @click="confirmDestructiveAction">确认</button>
        </div>
      </div>
    </div>

    <div v-if="renameDialog" class="cw-modal-backdrop cw-rename-backdrop" @click.self="closeRenameDialog">
      <form class="cw-modal cw-rename-dialog" role="dialog" aria-modal="true" aria-labelledby="cw-rename-title" @submit.prevent="saveRename()" @keydown.esc.prevent="closeRenameDialog">
        <div id="cw-rename-title" class="cw-modal-title">重命名标签</div>
        <label class="cw-rename-label" for="cw-rename-input">名称</label>
        <div class="cw-rename-input-row">
          <input
            id="cw-rename-input"
            ref="renameInputEl"
            v-model="renameDialog.title"
            class="cw-rename-input"
            type="text"
            maxlength="80"
            autocomplete="off"
          />
          <button
            class="cw-rename-ai-button"
            type="button"
            :disabled="renameDialog.aiBusy"
            title="使用 AI 根据草稿生成名称"
            aria-label="使用 AI 根据草稿生成名称"
            @click="generateRenameSuggestion"
          >
            <span v-if="renameDialog.aiBusy" class="cw-rename-spinner" aria-hidden="true"></span>
            <img v-else src="/icons/ai.svg" alt="" />
          </button>
        </div>
        <div class="cw-modal-actions">
          <button class="cw-btn" type="button" @click="closeRenameDialog">取消</button>
          <button class="cw-btn cw-btn-primary" type="submit" :disabled="!renameDialog.title.trim()">保存</button>
        </div>
      </form>
    </div>

    <div v-if="workspaceStatus.ready" class="composer-ws-main" :inert="workspaceStatus.transferring">
      <WorkspaceLayoutNode :node="state.layoutTree">
        <template #pane="{ paneId }">
      <section
        v-if="paneById(paneId)"
        :key="paneId"
        class="cw-pane"
        :data-pane-id="paneId"
        :class="{ 'is-active': paneId === state.activePaneId, 'is-drop-target': !!hoverZone[paneId] }"
        @dragover="onPaneDragOver($event, paneId)"
        @dragleave="onPaneDragLeave(paneId, $event)"
        @drop="onPaneDrop($event, paneId)"
      >
        <header class="cw-tab-bar">
          <div class="cw-tabs">
          <div class="cw-tabs-list" :data-pane-id="paneId">
          <button
            v-for="tab in visibleTabs(paneId)"
            :key="tab.id"
            class="cw-tab"
            :class="{ 'is-active': tab.id === paneById(paneId)?.activeTabId, 'is-incoming-before': incomingDrop.target?.anchorId === tab.id && !incomingDrop.target?.after, 'is-incoming-after': incomingDrop.target?.anchorId === tab.id && incomingDrop.target?.after }"
            :data-tab-id="tab.id"
            @pointerdown="trackDesktopTabPointer($event, tab.id)"
            type="button"
            @click="switchDraft(paneId, tab.id)"
            @contextmenu="onTabContextMenu($event, tab, paneId)"
            :title="draftTitle(tab)"
          >
            <span class="cw-tab-fmt" :data-fmt="tab.format">{{ tab.format === 'markdown' ? 'M' : 'T' }}</span>
            <span class="cw-tab-title">{{ draftTitle(tab) }}</span>
            <span class="cw-tab-close" @click.stop="removeDraft(tab.id)" title="删除草稿">×</span>
          </button>
          </div>
          <button class="cw-tab-add" type="button" @click="addDraft(paneId)" title="新建草稿">+</button>
          </div>
          <button
            v-if="collapsedTabs(paneId).length"
            class="cw-collapsed-trigger"
            type="button"
            :aria-expanded="collapsedMenu?.paneId === paneId"
            aria-haspopup="dialog"
            @click="toggleCollapsedMenu($event, paneId)"
          >
            <svg class="cw-collapsed-trigger-icon" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="6" width="14" height="11" rx="2"/><path d="M6 3h8M7.5 10h5"/></svg>
            <span>已收起 <span class="cw-collapsed-count">{{ collapsedTabs(paneId).length }}</span> 个</span>
            <svg class="cw-collapsed-chevron" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m4.5 6.5 3.5 3.5 3.5-3.5"/></svg>
          </button>
        </header>

       <DraftEditor
         v-if="activeTabOf(paneById(paneId))"
         :key="editorKey(paneById(paneId))"
         :draft="activeTabOf(paneById(paneId))"
         :pane-id="paneId"
          :is-active="paneId === state.activePaneId"
       />
        <div v-else class="cw-pane-empty">空分栏</div>

        <div v-if="hoverZone[paneId] || (incomingDrop.target?.paneId === paneId && !incomingDrop.target?.anchorId)" class="cw-drop-overlay">
          <div class="cw-drop-preview" :class="'is-' + (hoverZone[paneId] || incomingDrop.target?.zone || 'center')"></div>
        </div>
      </section>
        </template>
      </WorkspaceLayoutNode>
    </div>
    <div v-if="ctxMenu" class="cw-ctx-backdrop" @click="closeCtxMenu" @contextmenu.prevent="closeCtxMenu" @wheel="closeCtxMenu"></div>
    <div
      v-if="ctxMenu"
      class="cw-ctx-menu"
      :style="{ left: ctxMenu.x + 'px', top: ctxMenu.y + 'px' }"
      @contextmenu.prevent
    >
      <button class="cw-ctx-item cw-ctx-rename" type="button" @click="ctxAction('rename')">
        <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L8 18l-4 1 1-4Z"/></svg>
        <span>重命名</span>
      </button>
      <button v-if="canDetach" class="cw-ctx-item" type="button" @click="ctxAction('detach')">在独立窗口中打开</button>
      <div class="cw-ctx-sep"></div>
      <button class="cw-ctx-item" type="button" :disabled="visibleTabs(ctxMenu.paneId).length <= 1" @click="ctxAction('collapse')">收起当前</button>
      <button class="cw-ctx-item" type="button" :disabled="visibleTabs(ctxMenu.paneId).length <= 1" @click="ctxAction('collapseOthers')">收起其他</button>
      <div class="cw-ctx-sep"></div>
      <div class="cw-ctx-submenu">
        <button class="cw-ctx-item cw-ctx-sub-trigger" type="button">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12"/></svg>
          <span>关闭</span>
        </button>
        <div class="cw-ctx-sub-items">
          <button class="cw-ctx-item" type="button" @click="ctxAction('close')">关闭当前</button>
          <button class="cw-ctx-item" type="button" @click="ctxAction('closeOthers')">关闭其他</button>
          <button class="cw-ctx-item" type="button" @click="ctxAction('closeRight')">关闭右侧</button>
          <button class="cw-ctx-item" type="button" @click="ctxAction('closeLeft')">关闭左侧</button>
          <button class="cw-ctx-item" type="button" @click="ctxAction('closeAll')">关闭全部</button>
        </div>
      </div>
      <div class="cw-ctx-submenu">
        <button class="cw-ctx-item cw-ctx-sub-trigger" type="button">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><rect x="3" y="4" width="18" height="16" rx="1"/><path d="M12 4v16"/></svg>
          <span>拆分</span>
        </button>
        <div class="cw-ctx-sub-items">
          <button class="cw-ctx-item" type="button" @click="ctxAction('splitRight')">向右拆分</button>
          <button class="cw-ctx-item" type="button" @click="ctxAction('splitLeft')">向左拆分</button>
          <button class="cw-ctx-item" type="button" @click="ctxAction('splitTop')">向上拆分</button>
          <button class="cw-ctx-item" type="button" @click="ctxAction('splitBottom')">向下拆分</button>
        </div>
      </div>
    </div>
    <Teleport to="body">
      <div
        v-if="collapsedMenu"
        ref="collapsedMenuEl"
        class="cw-collapsed-menu"
        role="dialog"
        aria-label="已收起草稿"
        :style="{ left: collapsedMenu.left + 'px', top: collapsedMenu.top + 'px', maxHeight: collapsedMenu.maxHeight + 'px' }"
        @focusout="onCollapsedMenuFocusOut"
      >
        <header class="cw-collapsed-heading">
          <strong>已收起的草稿</strong>
        </header>
        <div class="cw-collapsed-list">
          <button v-for="tab in collapsedTabs(collapsedMenu.paneId)" :key="tab.id" class="cw-collapsed-item" type="button" :title="draftTitle(tab)" :aria-label="draftTitle(tab)" @pointerdown.prevent @click="restoreCollapsedTab(tab.id)">
            <span class="cw-collapsed-format" :data-fmt="tab.format" aria-hidden="true">{{ tab.format === 'markdown' ? 'M' : 'T' }}</span>
            <span class="cw-collapsed-title">{{ draftTitle(tab) }}</span>
            <svg class="cw-collapsed-restore" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15.5 5.5v5a3 3 0 0 1-3 3H4.5m4-4-4 4 4 4"/></svg>
          </button>
        </div>
        <footer class="cw-collapsed-footer">
          <button class="cw-collapsed-expand-all" type="button" @pointerdown.prevent @click="restoreCollapsedTab()">
            <span>全部展开</span>
          </button>
        </footer>
      </div>
    </Teleport>
  </div>
</template>
