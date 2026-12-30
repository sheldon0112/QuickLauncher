<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { SlidersHorizontal, Search, Terminal, Bell, RotateCcw } from "lucide-vue-next";
import { samePath } from "./platform";
import { autoStart, combination, loadPreferences, prefs, prefsError, registered, shortcutLabel, theme } from "./preferences";
import type { Kind, Options } from "./tools";

const tabs = [
  { title: "通用", icon: SlidersHorizontal },
  { title: "快捷启动", icon: Search },
  { title: "外观与日志", icon: Terminal },
  { title: "通知", icon: Bell },
];
const toolFields: { kind: Kind; label: string; field: "defaultJdk" | "defaultMaven" }[] = [
  { kind: "jdk", label: "全局默认 JDK", field: "defaultJdk" },
  { kind: "maven", label: "全局默认 Maven", field: "defaultMaven" },
];
const tab = ref(0), busy = ref(false), error = ref(""), toolOptions = ref<Options>();
onMounted(() => {
  void invoke<Options>("tool_options")
    .then((data) => (toolOptions.value = data))
    .catch(() => {});
});
async function pickTool(kind: Kind, field: "defaultJdk" | "defaultMaven") {
  busy.value = true;
  error.value = "";
  try {
    const dir = await invoke<string | null>("pick_folder", { kind });
    if (dir && prefs.value) prefs.value[field] = dir;
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}
let themeEdited = false;
window.addEventListener("storage", (e) => {
  if (!themeEdited && e.key === "theme") theme.value = e.newValue || "auto";
});
const previewFontSize = computed(() => {
  const n = Number(prefs.value?.fontSize);
  return Number.isFinite(n) ? Math.min(24, Math.max(10, n)) : 12;
});
const MODIFIER_KEYS = new Set(["Control", "Alt", "AltGraph", "Shift", "Meta", "OS"]);
const MODIFIER_CODE = /^(Control|Alt|Shift|Meta|OS)(Left|Right)$/;
const SHORTCUT_HINT = "请按下 Ctrl、Alt 或系统键，再搭配字母或空格";
function clearShortcutHint() {
  if (error.value === SHORTCUT_HINT) error.value = "";
}
function selectTab(index: number) {
  tab.value = index;
  clearShortcutHint();
}
function record(e: KeyboardEvent) {
  if (e.isComposing) return;
  if (e.key === "Tab") return;
  if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    (e.target as HTMLElement | null)?.blur();
    error.value = "";
    return;
  }
  e.preventDefault();
  if (e.repeat || MODIFIER_KEYS.has(e.key) || MODIFIER_CODE.test(e.code)) return;
  const key = combination(e);
  if (key) {
    prefs.value!.shortcut = key;
    error.value = "";
    return;
  }
  if (e.key === "Process" || e.key === "Unidentified" || e.key === "Dead") return;
  error.value = SHORTCUT_HINT;
}
async function reload() {
  busy.value = true;
  try {
    await loadPreferences();
    error.value = "";
  } catch (e) {
    prefsError.value = String(e);
  } finally {
    busy.value = false;
  }
}
async function reset() {
  busy.value = true;
  try {
    await loadPreferences(true);
    themeEdited = true;
    theme.value = "auto";
    error.value = "";
  } catch (e) { error.value = String(e); }
  finally { busy.value = false; }
}
async function checkUpdate() {
  try { await invoke("request_update_check"); }
  catch (e) { error.value = String(e); }
}
window.addEventListener("keydown", (e) => {
  if (e.isComposing || e.key !== "Escape" || e.defaultPrevented) return;
  const active = document.activeElement as HTMLInputElement | null;
  const tag = active?.tagName;
  if (prefs.value && ((tag === "INPUT" && active?.type !== "checkbox") || tag === "SELECT")) return;
  close();
});
function close() {
  if (!busy.value) void invoke("dismiss");
}
function matchedToolPath(kind: Kind, value: string | null | undefined): string {
  if (!value) return "";
  return toolOptions.value?.[kind].find((item) => samePath(item.path, value))?.path ?? value;
}
async function save() {
  busy.value = true;
  try {
    if (prefs.value) {
      prefs.value.defaultJdk = prefs.value.defaultJdk?.trim() || null;
      prefs.value.defaultMaven = prefs.value.defaultMaven?.trim() || null;
    }
    await invoke("save_preferences", { value: prefs.value, autoStart: autoStart.value });
    if (themeEdited) localStorage.theme = theme.value;
    await invoke("dismiss");
  } catch (e) { error.value = String(e); }
  finally { busy.value = false; }
}
</script>

<template>
  <div v-if="prefs" class="shell settings" :data-theme="theme">
    <aside>
      <h2>设置</h2>
      <button v-for="(item,i) in tabs" :key="item.title" :class="{ chosen: tab === i }" @click="selectTab(i)">
        <component :is="item.icon" />{{ item.title }}
      </button>
    </aside>
    <main>
      <h2>{{ tabs[tab].title }}</h2>
      <fieldset :disabled="busy">
        <template v-if="tab === 0">
          <label>登录系统时自动启动<input type="checkbox" v-model="autoStart" /></label>
          <label>启动时隐藏主窗口<input type="checkbox" v-model="prefs.silent" /></label>
          <label>退出时若有服务运行则提醒<input type="checkbox" v-model="prefs.confirmExit" /></label>
          <label>启动时自动检查更新<input type="checkbox" v-model="prefs.autoUpdate" /></label>
          <label>启动前自动构建缺失或已修改的本地依赖<input type="checkbox" v-model="prefs.autoBuildDeps" /></label>
          <template v-for="t in toolFields" :key="t.kind">
            <label :for="`default-${t.kind}`">
              {{ t.label }}
              <span class="tool-picker">
                <select
                  v-if="toolOptions"
                  :id="`default-${t.kind}`"
                  :value="matchedToolPath(t.kind, prefs[t.field])"
                  @change="prefs[t.field] = ($event.target as HTMLSelectElement).value || null"
                >
                  <option value="">跟随系统默认</option>
                  <option v-for="item in toolOptions[t.kind]" :key="item.path" :value="item.path">
                    {{ item.version }} — {{ item.path }}
                  </option>
                  <option
                    v-if="prefs[t.field] && !toolOptions[t.kind].some((item) => samePath(item.path, prefs![t.field]!))"
                    :value="prefs[t.field]!"
                  >
                    自定义 — {{ prefs[t.field] }}
                  </option>
                </select>
                <input
                  v-else
                  :id="`default-${t.kind}`"
                  type="text"
                  :value="prefs[t.field] ?? ''"
                  placeholder="跟随系统默认"
                  @input="prefs[t.field] = ($event.target as HTMLInputElement).value || null"
                />
                <button type="button" @click="pickTool(t.kind, t.field)">选择…</button>
              </span>
            </label>
          </template>
          <small>隐藏后可从菜单栏或系统托盘打开主窗口。默认工具链对未单独配置环境的项目生效。</small>
          <button class="blue" @click="checkUpdate">在主窗口检查更新</button>
        </template>
        <template v-else-if="tab === 1">
          <label>全局唤起快捷键<input aria-label="全局唤起快捷键" readonly :value="shortcutLabel" @keydown="record" @blur="clearShortcutHint" /></label>
          <small>点击输入框，按修饰键和字母或空格。{{ registered ? "" : "原快捷键不可用，请重新录制。" }}</small>
          <label>展示范围<select v-model="prefs.scope"><option value="all">全部应用</option><option value="current">当前项目</option><option value="favorites">收藏项目</option><option value="running">运行中应用</option></select></label>
          <label>排序方式<select v-model="prefs.sort"><option value="current">当前项目优先</option><option value="favorites">收藏优先</option><option value="name">应用名称</option></select></label>
          <label>已运行应用的默认操作<select v-model="prefs.runningAction"><option value="restart">重启</option><option value="logs">查看日志</option><option value="browser">打开浏览器</option></select></label>
          <label>唤起时清空搜索<input type="checkbox" v-model="prefs.clearQuery" /></label>
          <label>执行成功后收起<input type="checkbox" v-model="prefs.hideSuccess" /></label>
          <label>失去焦点时收起<input type="checkbox" v-model="prefs.hideBlur" /></label>
        </template>
        <template v-else-if="tab === 2">
          <label>主题<select v-model="theme" @change="themeEdited = true"><option value="auto">跟随系统</option><option value="light">浅色</option><option value="dark">深色</option></select></label>
          <label>日志字号<input type="number" min="10" max="24" v-model.number="prefs.fontSize" /></label>
          <label>自动换行<input type="checkbox" v-model="prefs.wrap" /></label>
          <label>高亮错误和警告<input type="checkbox" v-model="prefs.highlight" /></label>
          <label>日志筛选<select v-model="prefs.level"><option value="all">全部日志</option><option value="warn">警告和错误</option><option value="error">仅错误</option></select></label>
          <small>按行匹配 WARN、ERROR、Exception 和 FAILURE。复制全部日志包含被筛掉的行。</small>
          <pre
            :class="{ orange: prefs.highlight }"
            :style="{ fontSize: previewFontSize + 'px', whiteSpace: prefs.wrap ? 'pre-wrap' : 'pre' }"
          >WARN  2026-01-01 10:00:00 日志显示预览（用于查看字号、颜色高亮与自动换行效果）</pre>
        </template>
        <template v-else>
          <label>启动成功<input type="checkbox" v-model="prefs.notifyReady" /></label>
          <label>启动失败<input type="checkbox" v-model="prefs.notifyFailure" /></label>
          <label>服务异常退出<input type="checkbox" v-model="prefs.notifyExit" /></label>
          <small>通知包含应用名称，请在系统设置中允许 QuickLauncher 发送通知。</small>
        </template>
      </fieldset>
      <div v-if="error" class="red" role="alert">{{ error }}</div>
      <footer>
        <button :disabled="busy" @click="reset"><RotateCcw />恢复默认</button>
        <button :disabled="busy" @click="close">取消</button>
        <button class="save" :disabled="busy || !Number.isInteger(prefs.fontSize) || prefs.fontSize < 10 || prefs.fontSize > 24" @click="save">保存</button>
      </footer>
    </main>
  </div>
  <div v-else class="shell load-error" :data-theme="theme">
    <main>
      <h2>无法读取设置</h2>
      <div class="red" role="alert">{{ prefsError || error }}</div>
      <small>原配置文件已保留，修复或删除损坏文件后点击重试。</small>
      <footer>
        <button :disabled="busy" @click="reload">重试</button>
        <button :disabled="busy" @click="close">关闭</button>
      </footer>
    </main>
  </div>
</template>

<style scoped>
.settings { grid-template-columns: 178px 1fr; }
main { padding: 0 26px; }
h2 { font-size: 17px; margin: 24px 8px 18px; }
button { padding: 9px 12px; border-radius: 7px; }
.chosen { color: var(--accent); background: var(--soft); }
fieldset { border: 0; margin: 0; padding: 0 8px; overflow: auto; flex: 1; }
label { display: flex; align-items: center; justify-content: space-between; min-height: 40px; }
small { display: block; color: var(--muted); line-height: 1.6; margin: 4px 0 10px; }
input, select { width: 156px; padding: 5px; border-radius: 6px; background: var(--side); border: 1px solid var(--edge); color: var(--ink); }
.tool-picker { display: flex; align-items: center; gap: 6px; }
.tool-picker select, .tool-picker input { width: 220px; }
.tool-picker button { padding: 5px 10px; background: var(--side); color: var(--ink); border: 1px solid var(--edge); }
input[type=checkbox] { width: 17px; height: 17px; accent-color: var(--accent); }
input:focus { outline: 2px solid var(--accent); }
footer { height: 66px; padding: 0; }
footer button { margin: 0; }
footer button:first-child { margin-right: auto; }
.save { color: white; background: var(--accent); padding-inline: 20px; }
pre { padding: 14px; background: var(--log); overflow: auto; font: 12px/1.65 Menlo, monospace; }
.red { overflow-wrap: anywhere; max-height: 70px; overflow: auto; }
.load-error { grid-template-columns: 1fr; }
.load-error main { justify-content: center; max-width: 560px; margin: 0 auto; width: 100%; }
.load-error .red { max-height: 180px; user-select: text; padding: 12px; border-radius: 8px; background: var(--side); border: 1px solid var(--edge); }
.load-error footer { justify-content: flex-end; gap: 10px; }
.load-error footer button:first-child { margin-right: 0; }
</style>
