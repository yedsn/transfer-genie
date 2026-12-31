<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watchPostEffect } from "vue";
import { Marked } from "marked";
import DOMPurify from "dompurify";
import { hydrateInlineImages, imagePlaceholder, invalidateInlineImages } from "../workspace/inline-image-ui";

const props = defineProps<{ text: string; format?: string; filename?: string }>();
const root = ref<HTMLElement>();
const marked = new Marked({ renderer: { image: ({ href, text }) => imagePlaceholder(href, text).outerHTML, html: () => "" } });
const html = computed(() => DOMPurify.sanitize(marked.parse(props.text, { async: false, gfm: true, breaks: true }), {
  ALLOWED_TAGS: ["span", "p", "br", "h1", "h2", "h3", "h4", "h5", "h6", "strong", "em", "del", "blockquote", "ul", "ol", "li", "pre", "code", "a", "hr", "table", "thead", "tbody", "tr", "th", "td"],
  ALLOWED_ATTR: ["href", "title", "start"],
}));
function refreshImages() {
  if (root.value && props.filename) hydrateInlineImages(root.value, { filename: props.filename });
}
function retryMissingImages() {
  if (root.value) invalidateInlineImages(root.value, true);
  refreshImages();
}
watchPostEffect(() => {
  if (html.value) refreshImages();
});
onMounted(() => window.addEventListener('transfer-genie:inline-images-synced', retryMissingImages));
onUnmounted(() => window.removeEventListener('transfer-genie:inline-images-synced', retryMissingImages));
async function openLink(event: Event) {
  const link = event.target instanceof Element ? event.target.closest('a') : null;
  if (!link) return;
  event.preventDefault();
  event.stopPropagation();
  const href = link.getAttribute('href') || '';
  if (!/^https?:\/\//i.test(href)) return;
  try {
    await (window as any).transferGenieApi?.settings?.openUrl(href);
  } catch {
    // Keep the app in place if the system browser cannot open the link.
  }
}
</script>

<template>
  <div v-if="format === 'markdown'" ref="root" class="mobile-markdown" @click="openLink" v-html="html"></div>
  <p v-else class="mobile-plain-text">{{ text }}</p>
</template>
