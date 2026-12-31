import { wireDesktopImageRenderer } from "./inline-image-ui";

function loadLegacyScript(src: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = src;
    script.onload = () => resolve();
    script.onerror = () => reject(new Error(`Failed to load: ${src}`));
    document.head.appendChild(script);
  });
}

export async function loadLegacyEditorDeps() {
  const editorCss = document.createElement("link");
  editorCss.rel = "stylesheet";
  editorCss.href = "lib/editor.md/css/editormd.min.css";
  document.head.appendChild(editorCss);

  await loadLegacyScript("lib/jquery/jquery.min.js");
  await loadLegacyScript("lib/editor.md/lib/marked.min.js");
  await loadLegacyScript("lib/editor.md/lib/prettify.min.js");
  await loadLegacyScript("lib/editor.md/lib/raphael.min.js");
  await loadLegacyScript("lib/editor.md/lib/underscore.min.js");
  await loadLegacyScript("lib/editor.md/lib/sequence-diagram.min.js");
  await loadLegacyScript("lib/editor.md/lib/flowchart.min.js");
  await loadLegacyScript("lib/editor.md/lib/jquery.flowchart.min.js");
  await loadLegacyScript("lib/editor.md/editormd.min.js");
  wireDesktopImageRenderer();
}
