import { createApp } from "vue";
import DetachedEditor from "./DetachedEditor.vue";
import { loadLegacyEditorDeps } from "./editor-deps";
import "../services/tauri-api.js";
import "../styles.css";
import "./composer.css";
import "./detached.css";

void loadLegacyEditorDeps().then(() => createApp(DetachedEditor).mount("#draft-editor")).catch(error => {
  document.getElementById("draft-editor")!.textContent = String(error);
});
