<script setup lang="ts">
import { nextTick, onMounted, onUnmounted, ref } from "vue";
import DraftEditor from "./DraftEditor.vue";
import { captureWindowDrag, editorInvoke, editorListen, type DragPoint } from "./detached-controller";
import type { DraftTab } from "./composer-store";

const draft = ref<DraftTab>();
const pinned = ref(true);
const changingPin = ref(false);
const active = ref(false);
const busy = ref(false);
const error = ref("");
const sentCountdown = ref(0);
let countdownTimer: ReturnType<typeof setInterval> | undefined;
const listeners: (() => void)[] = [];
let cancelDrag: (() => void) | undefined;
let requestCounter = 0;
let revision = 0;
let savedRevision = 0;
let timer: ReturnType<typeof setTimeout> | undefined;
let saveQueue = Promise.resolve();
const replies = new Map<number, (error?: string) => void>();

function request(action: string, data: Record<string, unknown> = {}) {
  const request = ++requestCounter;
  return new Promise<void>((resolve, reject) => {
    function finish(reason?: string) {
      window.clearTimeout(timeout);
      replies.delete(request);
      if (reason) reject(new Error(reason));
      else resolve();
    }
    const timeout = action === "send" ? undefined : window.setTimeout(() => finish("主窗口未确认，请重试"), 8000);
    replies.set(request, finish);
    void editorInvoke("desktop_editor_action", { action, payload: { ...data, request } }).catch((e: unknown) => finish(String(e)));
  });
}

function save() {
  clearTimeout(timer);
  if (!draft.value) return saveQueue;
  const snapshot = { revision, text: draft.value.text, format: draft.value.format };
  const pending = saveQueue.then(async () => {
    if (snapshot.revision <= savedRevision) return;
    await request("edit", snapshot);
    savedRevision = snapshot.revision;
    error.value = "";
  });
  saveQueue = pending.catch(reason => { error.value = String(reason); });
  return pending;
}

function updateDraft(changes: Partial<Pick<DraftTab, "text" | "format">>) {
  if (!active.value || !draft.value) return;
  draft.value = { ...draft.value, ...changes };
  revision++;
  clearTimeout(timer);
  timer = setTimeout(() => { void save().catch(() => undefined); }, 100);
}

function keepSentDraft() {
  clearInterval(countdownTimer);
  sentCountdown.value = 0;
}

function closeSentDraft() {
  keepSentDraft();
  void complete("close-sent");
}

async function complete(action: "return" | "send" | "close-sent", point?: DragPoint) {
  if (!active.value || busy.value) return;
  (document.activeElement as HTMLElement | null)?.blur();
  busy.value = true;
  try {
    await nextTick();
    await save();
    await request(action, { point });
    if (action === "send") {
      sentCountdown.value = 5;
      countdownTimer = setInterval(() => {
        sentCountdown.value--;
        if (sentCountdown.value === 0) closeSentDraft();
      }, 1000);
      await nextTick();
      document.querySelector<HTMLElement>(".detached-send-confirm")?.focus();
    }
  } catch (reason) { error.value = String(reason); }
  finally { busy.value = false; }
}

function startReturn(event: PointerEvent) {
  if (event.button !== 0 || busy.value || !active.value) return;
  keepSentDraft();
  event.preventDefault();
  const startX = event.screenX;
  const startY = event.screenY;
  let moved = false;
  function move(next: PointerEvent) {
    moved ||= Math.hypot(next.screenX - startX, next.screenY - startY) >= 5;
  }
  window.addEventListener("pointermove", move, true);
  cancelDrag?.();
  cancelDrag = captureWindowDrag(point => {
    if (point.onMain) moved = true;
    if (moved) void editorInvoke("desktop_editor_action", { action: "preview", payload: point }).catch(() => undefined);
  }, point => {
    window.removeEventListener("pointermove", move, true);
    cancelDrag = undefined;
    void editorInvoke("desktop_editor_action", { action: "preview", payload: null }).catch(() => undefined);
    if (point?.onMain && moved) void complete("return", point);
  });
  (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
}

async function togglePinned() {
  if (changingPin.value) return;
  changingPin.value = true;
  const requested = !pinned.value;
  try {
    const actual = await editorInvoke("pin_desktop_editor", { pinned: requested });
    pinned.value = actual.pinned;
    error.value = actual.pinned === requested ? "" : "系统未更改窗口置顶状态";
  } catch (reason) { error.value = String(reason); }
  finally { changingPin.value = false; }
}

onMounted(async () => {
  try {
    listeners.push(...await Promise.all([
      editorListen("desktop-editor-activate", tab => { draft.value = tab; active.value = true; }),
      editorListen("desktop-editor-ack", message => replies.get(message.request)?.(message.error)),
      editorListen("settings-changed", () => window.dispatchEvent(new Event("transfer-genie:inline-image-scope-changed"))),
      editorListen("desktop-editor-close-requested", () => void complete("return")),
      editorListen("tauri://drag-drop", ({ paths, position }) => {
        if (!position || !paths?.length || !active.value) return;
        window.dispatchEvent(new CustomEvent("transfer-genie:inline-image-drop", {
          detail: { paths, x: position.x / window.devicePixelRatio, y: position.y / window.devicePixelRatio, handled: false },
        }));
      }),
    ]));
    const session = await editorInvoke("read_desktop_editor");
    draft.value = session.tab;
    pinned.value = session.geometry.pinned;
    active.value = session.active;
    (window as any).transferGenieComposer = {
      getSendHotkey: () => session.settings?.sendHotkey ?? "enter",
      getShortcutsEnabled: () => session.settings?.shortcutsEnabled !== false,
      sendActiveDraft: () => void complete("send"),
    };
    await nextTick();
    await editorInvoke("ready_desktop_editor");
  } catch (reason) { error.value = String(reason); }
});
onUnmounted(() => {
  clearTimeout(timer);
  keepSentDraft();
  cancelDrag?.();
  listeners.forEach(stop => stop());
});
</script>

<template>
  <section class="detached-editor-shell">
    <header class="detached-editor-header" @mousedown.self.left="editorInvoke('move_desktop_editor').catch(() => {})">
      <button class="cw-tab is-active detached-editor-tab" type="button" title="拖回主窗口" @pointerdown="startReturn">{{ draft?.title || '草稿' }}</button>
      <button class="cw-btn cw-btn-icon" type="button" :disabled="!active || changingPin" :aria-pressed="pinned" :title="pinned ? '解除置顶' : '置顶'" :aria-label="pinned ? '解除置顶' : '置顶'" @click="togglePinned">
        <svg viewBox="0 0 24 24" width="17" height="17" :fill="pinned ? 'currentColor' : 'none'" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round" aria-hidden="true"><path d="M8 3h8l-1 7 3 4v2H6v-2l3-4zM12 16v6"/></svg>
      </button>
      <button class="cw-btn cw-btn-icon" type="button" :disabled="!active || busy" title="关闭并收回" aria-label="关闭并收回" @click="complete('return')">×</button>
    </header>
    <div v-if="error" class="cw-ai-error" role="alert">{{ error }} <button type="button" @click="save().catch(() => {})">重试保存</button></div>
    <div class="detached-editor-content" :inert="!active || busy || sentCountdown > 0">
      <DraftEditor v-if="draft" :draft="draft" pane-id="detached" :update-draft="updateDraft" detached is-active />
    </div>
    <footer v-if="sentCountdown" class="detached-editor-footer" @keydown.enter.prevent="closeSentDraft" @keydown.esc.prevent.stop="keepSentDraft">
      <span role="status">发送完毕，{{ sentCountdown }} 秒后关闭标签</span>
      <button class="cw-btn" type="button" @click="keepSentDraft">保留</button>
      <button class="cw-btn cw-btn-danger detached-send-confirm" type="button" @click="closeSentDraft">关闭</button>
    </footer>
    <footer v-else class="detached-editor-footer">
      <button type="button" class="cw-btn cw-btn-primary" :disabled="!active || busy" @click="complete('send')">发送</button>
    </footer>
  </section>
</template>
