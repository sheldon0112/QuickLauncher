import { computed, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { isMac } from "./platform";

export type Preferences = {
  shortcut: string;
  silent: boolean;
  confirmExit: boolean;
  hideBlur: boolean;
  hideSuccess: boolean;
  clearQuery: boolean;
  scope: "all" | "favorites" | "current" | "running";
  sort: "current" | "favorites" | "name";
  runningAction: "restart" | "browser" | "logs";
  fontSize: number;
  wrap: boolean;
  highlight: boolean;
  level: "all" | "warn" | "error";
  autoUpdate: boolean;
  notifyReady: boolean;
  notifyFailure: boolean;
  notifyExit: boolean;
  autoBuildDeps: boolean;
  defaultJdk: string | null;
  defaultMaven: string | null;
};

export const prefs = ref<Preferences>();
export const prefsError = ref("");
export const autoStart = ref(false);
export const registered = ref(true);
export const theme = ref(localStorage.theme || "auto");
export const shortcutLabel = computed(() => {
  const shortcut = prefs.value?.shortcut || "";
  if (!shortcut) return "";
  return isMac
    ? shortcut
        .replace("Ctrl", "⌃")
        .replace("Alt", "⌥")
        .replace("Shift", "⇧")
        .replace("Super", "⌘")
        .replaceAll("+", " ")
    : shortcut.replace("Super", "Win");
});

let loadTicket = 0;

export async function loadPreferences(defaults = false) {
  const ticket = ++loadTicket;
  const [value, enabled, available] = await invoke<[Preferences, boolean, boolean]>(
    "preferences", { defaults },
  );
  if (ticket !== loadTicket) return;
  prefs.value = value;
  prefsError.value = "";
  autoStart.value = enabled;
  registered.value = available;
}

export function combination(event: KeyboardEvent) {
  const key = event.code === "Space" ? "Space" :
    /^Key[A-Z]$/.test(event.code) ? event.code.slice(3) : "";
  if (!key || !(event.ctrlKey || event.altKey || event.metaKey)) return "";
  return [event.ctrlKey && "Ctrl", event.altKey && "Alt", event.shiftKey && "Shift",
    event.metaKey && "Super", key].filter(Boolean).join("+");
}

export async function openSettings() {
  try {
    await invoke("open_settings");
  } catch (e) {
    alert("无法打开设置：" + e);
  }
}
