<script setup lang="ts">
import { onMounted, onBeforeUnmount, ref, watch } from 'vue';
import { Editor, defaultValueCtx, rootCtx, editorViewCtx, editorViewOptionsCtx, serializerCtx } from '@milkdown/kit/core';
import { commonmark, toggleStrongCommand, toggleEmphasisCommand, toggleInlineCodeCommand, wrapInHeadingCommand, wrapInBulletListCommand, wrapInOrderedListCommand, wrapInBlockquoteCommand, createCodeBlockCommand, sinkListItemCommand, liftListItemCommand, imageSchema } from '@milkdown/kit/preset/commonmark';
import { gfm } from '@milkdown/kit/preset/gfm';
import { history } from '@milkdown/kit/plugin/history';
import { clipboard } from '@milkdown/kit/plugin/clipboard';
import { $prose, callCommand, replaceAll } from '@milkdown/kit/utils';
import { Plugin, NodeSelection, TextSelection } from '@milkdown/kit/prose/state';
import { Decoration, DecorationSet } from '@milkdown/kit/prose/view';
import { selectedMention, mentionDeletion } from '../plugins/mention-editor';
import { downloadDraft, selectBot, pluginState } from '../plugins/plugin-store';
import { closeHistory, undo, redo } from '@milkdown/kit/prose/history';
import { lift } from '@milkdown/kit/prose/commands';
import '@milkdown/kit/prose/view/style/prosemirror.css';
import { hydrateInlineImages, imageFiles, imageSource, imagePlaceholder, importInlineImage, inlineScope } from '../workspace/inline-image-ui';
import { Fragment } from '@milkdown/kit/prose/model';

const props = defineProps<{ modelValue: string; disabled?: boolean; toolbarTarget?: string; showDismissKeyboard?: boolean }>();
const emit = defineEmits<{ 'update:modelValue': [value: string]; dismissKeyboard: []; ready: [] }>();
const host = ref<HTMLElement | null>(null);
const fallback = ref<HTMLTextAreaElement | null>(null);
const ready = ref(false);
const failed = ref(false);
const active = ref<string[]>([]);
const linkOpen = ref(false);
const linkUrl = ref('');
const linkError = ref('');
const imageError = ref('');
const selectedImage = ref<{ position: number; src: string; alt: string }>();
const editingImageAlt = ref(false);
const editedImageAlt = ref('');
let editor: Editor | undefined;
let destroyed = false;
let replacing = false;
let lastSource = props.modelValue;
let linkSelection: { from: number; to: number } | undefined;
const tools = [
  { id: 'bold', label: '粗体', glyph: 'B' },
  { id: 'italic', label: '斜体', glyph: 'I' },
  { id: 'heading', label: '标题', glyph: 'H₂' },
  { id: 'bullets', label: '无序列表', glyph: '• ≡' },
  { id: 'numbered', label: '有序列表', glyph: '1. ≡' },
  { id: 'indent', label: '增加缩进', glyph: 'indent' },
  { id: 'outdent', label: '减少缩进', glyph: 'outdent' },
  { id: 'quote', label: '引用', glyph: '❝' },
  { id: 'code', label: '代码', glyph: '</>' },
  { id: 'link', label: '链接', glyph: 'link' },
  { id: 'image', label: '插入图片', glyph: '▧' },
  { id: 'undo', label: '撤销', glyph: 'undo' },
  { id: 'redo', label: '重做', glyph: 'redo' },
];
function updateActive() {
  if (!ready.value || !editor) return;
  const { selection, storedMarks } = editor.ctx.get(editorViewCtx).state;
  if (selection instanceof NodeSelection && selection.node.type.name === 'image') {
    selectedImage.value = { position: selection.from, src: selection.node.attrs.src, alt: selection.node.attrs.alt || '' };
  } else {
    selectedImage.value = undefined;
    editingImageAlt.value = false;
  }
  const marks = storedMarks || selection.$from.marks();
  active.value = marks.map(mark => ({ strong: 'bold', emphasis: 'italic', inlineCode: 'code', link: 'link' }[mark.type.name] || mark.type.name));
  for (let depth = selection.$from.depth; depth > 0; depth--) {
    const name = selection.$from.node(depth).type.name;
    const tool = { heading: 'heading', bullet_list: 'bullets', ordered_list: 'numbered', blockquote: 'quote', code_block: 'code' }[name];
    if (tool) active.value.push(tool);
  }
}
const sync = $prose(ctx => new Plugin({
  props:{
    decorations(state) {
      const label = selectedMention();
      const decorations: Decoration[] = [];
      let ordinal = 0;
      if (label) state.doc.descendants((node, pos) => {
        if (!node.isText || !node.text) return;
        let index = node.text.indexOf(label);
        while (index >= 0) {
          if (ordinal++ === downloadDraft.ordinal) {
            const attributes: Record<string,string> = {class:'bot-mention-token'};
            if (downloadDraft.enabled) Object.assign(attributes, {'data-download-mention':'', role:'button', tabindex:'0', 'aria-haspopup':'menu', 'aria-label':label+'，选择本次下载出口'});
            decorations.push(Decoration.inline(pos+index,pos+index+label.length,attributes));
            break;
          }
          index = node.text.indexOf(label, index+label.length);
        }
      });
      return DecorationSet.create(state.doc, decorations);
    },
    handleKeyDown(view,event){if(event.isComposing || !['Backspace','Delete'].includes(event.key))return false;return deleteMention(view,event.key==='Backspace'?'backward':'forward');},
    handleDOMEvents:{
      'bot-insert-mention'(view,event){
        const detail=(event as CustomEvent).detail;
        const {from,to}=view.state.selection;
        if(!detail || from-detail.query.length-1<0 || view.state.doc.textBetween(from-detail.query.length-1,to)!=='@'+detail.query)return false;
        view.dispatch(view.state.tr.insertText(detail.text,from-detail.query.length-1,to));
        detail.handled=true;
        view.focus();
        return true;
      },
      beforeinput(view,event){const type=(event as InputEvent).inputType;if(!type?.startsWith('delete'))return false;const removed=deleteMention(view,type.includes('Backward')?'backward':'forward');if(removed)event.preventDefault();return removed;}
    },
  },
  // Synchronous serialization keeps the last keystroke available to Send,
  // background persistence and unmount; do not debounce editor -> draft state.
  view: view => {
    let previousMarkdown = ctx.get(serializerCtx)(view.state.doc);
    return { update(view, previous) {
      if (!previous.doc.eq(view.state.doc)) {
        const value = ctx.get(serializerCtx)(view.state.doc);
        // Heading IDs and cursor plugins can change node attributes on focus.
        // Those are not edits: retain the untouched source byte-for-byte.
        if (!replacing && value !== previousMarkdown) {
          lastSource = value;
          emit('update:modelValue', value);
        }
        previousMarkdown = value;
      }
      updateActive();
      // iOS composition and undo may commit after the DOM input event.
      queueMicrotask(() => {
        if (!destroyed && view.dom.isConnected) view.dom.dispatchEvent(new CustomEvent('bot-editor-change', { bubbles: true }));
      });
    } };
  },
}));
function deleteMention(view:any,direction:string){
  let deletion:{from:number;to:number}|null=null;
  const {from,to}=view.state.selection;
  view.state.doc.descendants((node:any,pos:number)=>{if(!node.isText || deletion)return;const range=mentionDeletion(node.text,from-pos,to-pos,direction);if(range)deletion={from:pos+range.from,to:pos+range.to};});
  if(!deletion)return false;
  const range=deletion as {from:number;to:number};selectBot('');view.dispatch(view.state.tr.delete(range.from,range.to));return true;
}
onMounted(async () => {
  try {
    editor = Editor.make().config(ctx => {
      ctx.set(rootCtx, host.value);
      ctx.set(defaultValueCtx, props.modelValue);
      ctx.set(editorViewOptionsCtx, {
        editable: () => !props.disabled,
        attributes: { role: 'textbox', 'aria-label': '消息内容', 'aria-multiline': 'true', 'data-placeholder': '写下你的想法…', tabindex: '0' },
        // Image nodes retain their Markdown identity without fetching private
        // or tracking URLs. Raw HTML uses Milkdown's inert text node.
        nodeViews: { image: (node, view, getPos) => {
          const wrapper = document.createElement('span');
          const dom = imagePlaceholder(node.attrs.src, node.attrs.alt || '图片');
          dom.classList.add('mobile-editor-image-placeholder');
          wrapper.append(dom);
          wrapper.addEventListener('click', event => {
            if (props.disabled || (event.target as Element)?.closest('button')) return;
            const position = getPos();
            if (position === undefined) return;
            event.preventDefault();
            view.dispatch(view.state.tr.setSelection(NodeSelection.create(view.state.doc, position)));
          });
          queueMicrotask(() => hydrateInlineImages(wrapper, { draft: true }));
          return { dom: wrapper };
        } },
        handleDOMEvents: { click: (_view, event) => {
          if ((event.target as Element)?.closest('a')) { event.preventDefault(); return true; }
          return false;
        } },
      });
    }).use(commonmark).use(gfm).use(history).use(clipboard).use(sync);
    await editor.create();
    if (destroyed) { await editor.destroy(); return; }
    ready.value = true;
    if (props.modelValue !== lastSource) setSource(props.modelValue);
    updateActive();
    emit('ready');
  } catch {
    // Preserve unsupported source rather than silently losing a restored draft.
    if (destroyed) { void editor?.destroy().catch(() => undefined); return; }
    failed.value = true;
    void editor?.destroy().catch(() => undefined);
    editor = undefined;
    requestAnimationFrame(() => { if (!destroyed) emit('ready'); });
  }
});
function focusEditor() {
  if (props.disabled) return false;
  const target = failed.value ? fallback.value : ready.value && editor ? editor.ctx.get(editorViewCtx).dom : null;
  if (!target) return false;
  target.focus({ preventScroll: true });
  return document.activeElement === target;
}
defineExpose({ focusEditor });
function setSource(value: string) {
  if (!ready.value || !editor || value === lastSource) return;
  replacing = true;
  try { editor.action(replaceAll(value)); lastSource = value; }
  catch { failed.value = true; }
  finally { replacing = false; }
}
watch(() => props.modelValue, setSource);
watch(()=>[pluginState.target,pluginState.mentionText],()=>{if(ready.value && editor){const view=editor.ctx.get(editorViewCtx);view.dispatch(view.state.tr);}});
watch(() => props.disabled, () => {
  if (ready.value) editor?.ctx.get(editorViewCtx).setProps({ editable: () => !props.disabled });
});
function format(id: string) {
  if (!ready.value || !editor || props.disabled) return;
  const view = editor.ctx.get(editorViewCtx);
  if (id === 'image') { void chooseImages(); return; }
  if (id === 'link') {
    linkSelection = { from: view.state.selection.from, to: view.state.selection.to };
    linkUrl.value = view.state.selection.$from.marks().find(mark => mark.type.name === 'link')?.attrs.href || '';
    linkError.value = '';
    linkOpen.value = true;
    return;
  }
  view.dom.focus({ preventScroll: true });
  if (id === 'undo') undo(view.state, view.dispatch);
  else if (id === 'redo') redo(view.state, view.dispatch);
  else if (id === 'outdent') {
    if (!editor.action(callCommand(liftListItemCommand.key))) lift(view.state, view.dispatch);
  } else if (id === 'indent') {
    if (!editor.action(callCommand(sinkListItemCommand.key))) editor.action(callCommand(wrapInBlockquoteCommand.key));
  } else if (id === 'heading') editor.action(callCommand(wrapInHeadingCommand.key, active.value.includes('heading') ? 0 : 2));
  else if (id === 'code') {
    const { from, to } = view.state.selection;
    if (view.state.doc.textBetween(from, to, '\n').includes('\n') || view.state.selection.$from.parent.type.name === 'code_block') editor.action(callCommand(createCodeBlockCommand.key));
    else editor.action(callCommand(toggleInlineCodeCommand.key));
  } else {
    const command = { bold: toggleStrongCommand, italic: toggleEmphasisCommand, bullets: wrapInBulletListCommand, numbered: wrapInOrderedListCommand, quote: wrapInBlockquoteCommand }[id];
    if (command) editor.action(callCommand(command.key));
  }
  updateActive();
}

async function insertImages(files: Array<File | { path: string; name: string }>, from?: number, to = from) {
  if (!editor || !files.length || props.disabled || destroyed) return;
  const view = editor.ctx.get(editorViewCtx);
  const selection = view.state.selection;
  const resolvingScope = inlineScope();
  const images = files.map(file => ({ file, id: crypto.randomUUID(), alt: file.name || '图片' }));
  const start = Math.min(from ?? selection.from, view.state.doc.content.size);
  const end = Math.min(to ?? selection.to, view.state.doc.content.size);
  const nodes = images.map(({ id, alt }) => imageSchema.type(editor!.ctx).create({ src: imageSource(id), alt }));
  const tr = view.state.tr.setSelection(TextSelection.create(view.state.doc, start, end));
  tr.replaceWith(start, end, Fragment.fromArray(nodes));
  view.dispatch(tr.scrollIntoView());
  const scope = await resolvingScope;
  await Promise.all(images.map(async ({ file, id }) => {
    try { await importInlineImage('path' in file ? file.path : file, scope, id); }
    catch (error) { imageError.value = String(error); }
  }));
  if (host.value && !destroyed) hydrateInlineImages(host.value, { scope, draft: true, refresh: Date.now() });
}

async function chooseImages(replace = selectedImage.value) {
  if (!editor || props.disabled) return;
  const view = editor.ctx.get(editorViewCtx);
  const { from, to } = view.state.selection;
  const original = view.state.doc;
  try {
    const selection = await (window as any).transferGenieApi.mobileIntegration.selectMedia(replace ? 1 : 10);
    if (destroyed || props.disabled || original !== view.state.doc) return;
    const items = (selection?.items || []).filter((item: any) => item.mediaType === 'image');
    await insertImages(items.map((item: any) => ({ path: item.path, name: replace?.alt || item.originalName })), from, to);
  } catch (error) { if (!/cancel/i.test(String(error))) imageError.value = String(error); }
}

function editImageAlt() {
  if (!selectedImage.value) return;
  editedImageAlt.value = selectedImage.value.alt;
  editingImageAlt.value = true;
}

function changeSelectedImage(remove = false) {
  if (!editor || !selectedImage.value || props.disabled) return;
  const view = editor.ctx.get(editorViewCtx);
  const { position, src } = selectedImage.value;
  const node = view.state.doc.nodeAt(position);
  if (node?.type.name !== 'image' || node.attrs.src !== src) return;
  const tr = view.state.tr;
  if (remove) tr.delete(position, position + node.nodeSize);
  else tr.setNodeMarkup(position, undefined, { ...node.attrs, alt: editedImageAlt.value });
  view.dispatch(closeHistory(tr));
  editingImageAlt.value = false;
  view.focus();
}

function pasteImage(event: ClipboardEvent) {
  const files = imageFiles(event.clipboardData?.files);
  if (!files.length) return;
  event.preventDefault();
  event.stopPropagation();
  void insertImages(files).catch(error => { imageError.value = String(error); });
}

function dropImage(event: DragEvent) {
  const files = imageFiles(event.dataTransfer?.files);
  if (!files.length) return;
  event.preventDefault();
  event.stopPropagation();
  const point = editor?.ctx.get(editorViewCtx).posAtCoords({ left: event.clientX, top: event.clientY });
  void insertImages(files, point?.pos).catch(error => { imageError.value = String(error); });
}
function closeLink() {
  linkOpen.value = false;
  editor?.ctx.get(editorViewCtx).dom.focus({ preventScroll: true });
}
function saveLink() {
  const href = linkUrl.value.trim();
  if (!/^https?:\/\/[^\s]+$/i.test(href)) { linkError.value = '请输入完整的 http 或 https 链接'; return; }
  if (!editor || !linkSelection || props.disabled) return;
  const view = editor.ctx.get(editorViewCtx);
  view.dispatch(view.state.tr.setSelection(TextSelection.create(view.state.doc, linkSelection.from, linkSelection.to)));
  if (linkSelection.from === linkSelection.to) {
    const mark = view.state.schema.marks.link.create({ href });
    view.dispatch(view.state.tr.replaceSelectionWith(view.state.schema.text(href, [mark]), false));
  } else {
    const mark = view.state.schema.marks.link.create({ href });
    view.dispatch(view.state.tr.removeMark(linkSelection.from, linkSelection.to, mark.type).addMark(linkSelection.from, linkSelection.to, mark));
  }
  closeLink();
}
onBeforeUnmount(() => { destroyed = true; if (ready.value) void editor?.destroy(); });
</script>

<template>
  <div class="mobile-rich-editor">
    <Teleport :to="toolbarTarget || 'body'" :disabled="!toolbarTarget" defer>
    <div class="mobile-editor-format-bar">
    <form v-if="linkOpen" class="mobile-editor-link-form" aria-label="设置链接" @submit.prevent="saveLink" @keydown.esc.stop.prevent="closeLink">
      <input v-model="linkUrl" type="url" aria-label="链接地址" placeholder="https://…" :disabled="disabled" />
      <button type="button" aria-label="取消链接" @click="closeLink">取消</button><button type="submit" :disabled="disabled">确定</button>
      <p v-if="linkError" role="alert">{{ linkError }}</p>
    </form>
    <div v-if="selectedImage" class="mobile-editor-link-form" aria-label="图片操作">
      <form v-if="editingImageAlt" @submit.prevent="changeSelectedImage()">
        <input v-model="editedImageAlt" aria-label="图片说明" :disabled="disabled" />
        <button type="submit" :disabled="disabled">保存说明</button>
      </form>
      <template v-else>
        <button type="button" :disabled="disabled" @pointerdown.prevent @click="editImageAlt">编辑说明</button>
        <button type="button" :disabled="disabled" @pointerdown.prevent @click="chooseImages()">替换图片</button>
        <button type="button" :disabled="disabled" @pointerdown.prevent @click="changeSelectedImage(true)">删除图片</button>
      </template>
    </div>
    <div class="mobile-markdown-toolbar" role="toolbar" aria-label="Markdown 格式工具">
      <button v-if="showDismissKeyboard" class="is-dismiss-keyboard" type="button" aria-label="收起键盘" title="收起键盘" @click="emit('dismissKeyboard')">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg>
      </button>
      <button v-for="tool in tools" :key="tool.id" type="button" :aria-label="tool.label" :title="tool.label" :aria-pressed="active.includes(tool.id)" :class="`is-${tool.id}`" :disabled="disabled || !ready || failed" @pointerdown.prevent @click="format(tool.id)">
        <svg v-if="['indent', 'outdent'].includes(tool.id)" viewBox="0 0 24 24" aria-hidden="true"><path d="M11 5h9M11 10h9M11 15h9M4 20h16"/><path :d="tool.id === 'indent' ? 'm4 7 3 4-3 4' : 'm7 7-3 4 3 4'"/></svg>
        <svg v-else-if="tool.id === 'link'" viewBox="0 0 24 24" aria-hidden="true"><path d="m10 13 4-4M8 15l-1 1a4 4 0 0 1-6-6l4-4a4 4 0 0 1 6 0m2 3 1-1a4 4 0 0 1 6 6l-4 4a4 4 0 0 1-6 0"/></svg>
        <svg v-else-if="['undo', 'redo'].includes(tool.id)" viewBox="0 0 24 24" aria-hidden="true" :class="{ 'is-mirrored': tool.id === 'redo' }"><path d="M4 9h9a6 6 0 0 1 0 12M4 9l5-5M4 9l5 5"/></svg>
        <span v-else aria-hidden="true">{{ tool.glyph }}</span>
      </button>
    </div>
    </div>
    </Teleport>
    <p v-if="failed" class="mobile-inline-error" role="status">此内容暂不能以富文本编辑，已保留原文。</p>
    <textarea v-if="failed" ref="fallback" :value="modelValue" :disabled="disabled" aria-label="消息内容" @input="emit('update:modelValue', ($event.target as HTMLTextAreaElement).value)"></textarea>
    <p v-if="imageError" class="mobile-inline-error" role="alert">{{ imageError }}</p>
    <div ref="host" v-show="!failed" class="mobile-rich-editor-host mobile-markdown" :aria-busy="!ready" @paste.capture="pasteImage" @dragover="($event.dataTransfer?.types.includes('Files')) && $event.preventDefault()" @drop.capture="dropImage"></div>
  </div>
</template>
