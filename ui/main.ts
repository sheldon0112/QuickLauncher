import Quick from "./Quick.vue";
import { createApp, watch } from "vue";
import App from "./App.vue";
import Settings from "./Settings.vue";
import "./style.css";
import { invoke } from "@tauri-apps/api/core";
import { isMac } from "./platform";
import { combination, loadPreferences, openSettings, prefs, prefsError, theme } from "./preferences";

const quick = location.search === "?quick";
const settings = location.search === "?settings";
async function mount() {
  try {
    await loadPreferences();
  } catch (e) {
    if (settings) {
      prefsError.value = String(e);
    } else {
      document.querySelector("#app")!.textContent = "无法读取设置：" + e;
      return;
    }
  }
  if (!settings) {
    watch(theme, (value) => (localStorage.theme = value));
    window.addEventListener("storage", (e) => {
      if (e.key === "theme") theme.value = e.newValue || "auto";
    });
    window.addEventListener("preferences-changed", () => {
      void loadPreferences().catch((e) => console.error(e));
    });
    window.addEventListener("keydown", (event) => {
      if (event.isComposing) return;
      const openSettingsKey =
        (isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.code === "Comma";
      if (openSettingsKey) {
        event.preventDefault();
        if (!event.repeat) void openSettings();
      } else if (combination(event) === prefs.value!.shortcut) {
        event.preventDefault();
        if (!event.repeat) void invoke(quick ? "dismiss" : "quick");
      }
    });
  }
  createApp(settings ? Settings : quick ? Quick : App).mount("#app");
}
void mount();
