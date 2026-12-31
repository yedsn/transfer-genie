import { marked } from "marked";

const prefix = "transfer-genie-attachment://";
const imageId = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const invoke = (command: string, args?: object) => (window as any).__TAURI__.core.invoke(command, args);
export const inlineScope = (): Promise<string> => invoke("inline_image_scope");
const supported = /\.(png|jpe?g|webp|gif|bmp)$/i;
export const supportedImagePath = (path: string) => supported.test(path);
export function imageFiles(files?: FileList | null) {
  return Array.from(files || []).filter(file => file.type.startsWith("image/") || supported.test(file.name));
}

export function inlineId(href: string) {
  const id = href.startsWith(prefix) && href.slice(prefix.length);
  return id && imageId.test(id) ? id.toLowerCase() : "";
}

export function imageMarkup(id: string, alt: string) {
  return "![" + alt.replace(/[\\\[\]]/g, "\\$&").replace(/[\r\n]/g, " ") + "](" + prefix + id + ")";
}

export const imageSource = (id: string) => prefix + id;

const pendingSends = new Map<string, { text: string; id: string }>();
export function inlineClientId(draftId: string | undefined, text: string) {
  if (!draftId) return crypto.randomUUID();
  const saved = pendingSends.get(draftId);
  if (saved?.text === text) return saved.id;
  const id = crypto.randomUUID();
  pendingSends.set(draftId, { text, id });
  return id;
}

export function finishInlineSend(draftId: string | undefined, clientId: string | undefined) {
  if (draftId && pendingSends.get(draftId)?.id === clientId) pendingSends.delete(draftId);
}

export async function importInlineImage(file: File | string, scope: string, id: string) {
  const name = typeof file === "string" ? file.split(/[/\\]/).pop() : file.name;
  if (typeof file !== "string" && file.size > 32 * 1024 * 1024) throw new Error("图片超过 32 MiB");
  const source = typeof file === "string" ? { path: file } : { data: Array.from(new Uint8Array(await file.arrayBuffer())) };
  await invoke("import_inline_image", { scope, id, name: name || "图片", ...source });
}

export function inlineSendParameters(text: string, format: string, sourceMessage?: string, draftId?: string, clientId?: string) {
  if (format !== "markdown" || !text.includes(prefix)) return {};
  let found = false;
  marked.walkTokens(marked.lexer(text), (token) => {
    if (token.type === "image" && inlineId(token.href)) found = true;
  });
  if (!found) return {};
  return inlineScope().then(scope => ({ clientId: clientId || inlineClientId(draftId, text), inlineImages: { scope, sourceMessage } }));
}

type Owner = { scope?: string; filename?: string; draft?: boolean; refresh?: number };
const loading = new WeakMap<Element, { key: string }>();

export function invalidateInlineImages(root: ParentNode = document, failedOnly = false) {
  for (const element of root.querySelectorAll<HTMLElement>("[data-inline-image]")) {
    if (failedOnly && !element.querySelector("button")) continue;
    loading.delete(element);
    element.textContent = element.dataset.inlineLabel || "图片";
  }
}

export function imagePlaceholder(href: string, label: string) {
  const element = document.createElement("span");
  element.className = "tg-inline-image";
  element.textContent = label || "图片";
  const id = inlineId(href);
  if (id) element.dataset.inlineImage = id;
  return element;
}

export function hydrateInlineImages(container: Element, owner: Owner) {
  for (const element of container.querySelectorAll<HTMLElement>("[data-inline-image]")) {
    const id = element.dataset.inlineImage;
    if (!id || !imageId.test(id)) continue;
    const key = JSON.stringify(owner);
    if (loading.get(element)?.key === key) continue;
    const label = element.dataset.inlineLabel || element.textContent || "图片";
    element.dataset.inlineLabel = label;
    const job = { key };
    loading.set(element, job);
    element.textContent = label;
    async function load() {
      const scope = owner.scope || await inlineScope();
      let verified;
      if (owner.draft) {
        try { verified = await invoke("preview_inline_image", { id, scope }); }
        catch (reason) {
          if (!owner.filename) throw reason;
          verified = await invoke("preview_inline_image", { id, scope, filename: owner.filename });
        }
      } else if (owner.filename) {
        verified = await invoke("preview_inline_image", { id, scope, filename: owner.filename });
      }
      if (scope !== await inlineScope() || loading.get(element) !== job || !element.isConnected) return;
      if (!verified || !/^image\/(png|jpeg|gif|webp|bmp)$/.test(verified.mime)) throw new Error("图片不可用");
      const image = document.createElement("img");
      image.alt = label;
      image.loading = "lazy";
      image.src = "data:" + verified.mime + ";base64," + verified.data;
      element.replaceChildren(image);
    }
    void load().catch(() => {
      if (loading.get(element) !== job || !element.isConnected) return;
      const retry = document.createElement("button");
      retry.type = "button";
      retry.textContent = "重试图片";
      retry.onclick = (event) => {
        event.stopPropagation();
        loading.delete(element);
        hydrateInlineImages(container, owner);
      };
      element.replaceChildren(label + " ", retry);
    });
  }
}

export function wireDesktopImageRenderer() {
  const editormd = (window as any).editormd;
  const original = editormd.markedRenderer;
  editormd.markedRenderer = (...args: unknown[]) => {
    const renderer = original.apply(editormd, args);
    renderer.image = (href: string, _title: string, alt: string) => imagePlaceholder(href, alt).outerHTML;
    return renderer;
  };
}
