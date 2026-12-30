<script setup lang="ts">
import { computed, ref, nextTick, watch, onMounted } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { Search, Play, RotateCw, PanelTop, Square, Settings, Globe, Terminal } from "lucide-vue-next";
import { canOpenBrowser, formatPort, readAliases, readFavorites, stableRecord, syncPorts, type Module, type Snapshot } from "./modules";
import { baseName, isAbsPath, pathSegments } from "./platform";
import { prefs, theme, shortcutLabel, openSettings } from "./preferences";
const input = ref<HTMLInputElement>(),
  query = ref(""),
  selected = ref(0),
  warning = ref(""),
  loadError = ref(""),
  busy = ref(false);
const items = ref<Module[]>([]),
  states = ref<Record<string, string>>({}),
  aliases = ref<Record<string, string>>({});
const project = (m: Module) => m.project;
const label = (m: Module) =>
  aliases.value[project(m)] || baseName(project(m));
const middlePath = (m: Module) => {
  if (isAbsPath(m.id)) {
    const trimmed = m.id.replace(/[\\/]+$/, "");
    const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
    return cut > 0 ? trimmed.slice(0, cut) : project(m);
  }
  return pathSegments(m.id).slice(1, -1).join("/") || project(m);
};
const failures = ref<Record<string, string>>({});
const instances = ref<Snapshot["instances"]>({});
const urls = ref<Record<string, string>>({});
const active = (m: Module) => Object.hasOwn(instances.value, m.id);
const favorites = ref<string[]>([]);
const currentProject = ref("");
const results = computed(() =>
  items.value.filter((m) => {
    const scope = prefs.value!.scope;
    if (scope === "running" && !active(m)) return false;
    if (scope === "favorites" && !favorites.value.includes(m.project)) return false;
    if (scope === "current" && currentProject.value !== m.project) return false;
    const text = (label(m) + " " + m.id + " " + (m.port ?? "")).toLowerCase();
    return query.value
      .trim()
      .toLowerCase()
      .split(/\s+/)
      .every((term) => text.includes(term));
  }),
);
let session = 0,
  pending = 0;
const ready = ref(false);
function invalidate() {
  ++session;
  ready.value = false;
  items.value = [];
  failures.value = {};
  states.value = {};
  instances.value = {};
  urls.value = {};
  loadError.value = "";
  busy.value = false;
}
function dismiss() {
  invalidate();
  return invoke("dismiss");
}
function sorted(list: Module[]) {
  if (prefs.value!.sort === "name")
    return [...list].sort((a,b) => baseName(a.id).localeCompare(baseName(b.id)));
  const rank = (m: Module) =>
    prefs.value!.sort === "current" && project(m) === currentProject.value
      ? 0
      : favorites.value.includes(project(m))
        ? 1
        : 2;
  return [...list].sort((a, b) => rank(a) - rank(b));
}
async function refresh(ticket: number) {
  if (ticket !== session || pending === ticket || busy.value) return;
  pending = ticket;
  try {
    const s = await invoke<Snapshot>("snapshot", { id: "" });
    if (ticket !== session || busy.value) return;
    failures.value = s.failures ?? {};
    states.value = stableRecord(states.value, s.states);
    const id = results.value[selected.value]?.id;
    if (s.catalog) {
      const list = sorted(s.catalog);
      if (
        list.length !== items.value.length ||
        list.some(
          (m, i) =>
            m.id !== items.value[i].id || m.project !== items.value[i].project,
        )
      ) {
        items.value = list;
      }
    }
    syncPorts(items.value, s.ports);
    // 列表和端口都可能改变筛选结果，原目标消失时等待用户重新选择。
    instances.value = stableRecord(instances.value, s.instances);
    urls.value = stableRecord(urls.value, s.urls ?? {});
    if (id) selected.value = results.value.findIndex((m) => m.id === id);
    loadError.value = "";
    ready.value = true;
  } catch (e) {
    if (ticket === session) {
      loadError.value = String(e);
      ready.value = false;
    }
  } finally {
    if (pending === ticket) pending = 0;
  }
}
async function load(ticket: number) {
  if (pending === ticket) return;
  pending = ticket;
  try {
    const list = await invoke<Module[]>("modules");
    if (ticket !== session) return;
    items.value = sorted(list);
  } catch (e) {
    if (ticket === session) loadError.value = String(e);
    return;
  } finally {
    if (pending === ticket) pending = 0;
  }
  await refresh(ticket);
}
function open() {
  invalidate();
  currentProject.value = localStorage.project || "";
  favorites.value = readFavorites();
  aliases.value = readAliases();
  if (prefs.value!.clearQuery) query.value = "";
  selected.value = 0;
  warning.value = "";
  input.value?.focus();
  void load(session);
}
async function run(m?: Module, action?: "stop" | "diagnosis") {
  if (
    !ready.value ||
    !m ||
    busy.value ||
    !items.value.includes(m) ||
    !states.value[m.id] ||
    states.value[m.id] === "处理中" ||
    (action === "stop" && !active(m))
  )
    return;
  const op = action ?? (active(m) ? prefs.value!.runningAction : "start");
  if (op === "browser" && !canOpenBrowser(states.value[m.id], urls.value[m.id])) {
    warning.value = "服务尚未就绪，暂无法打开网页";
    return;
  }
  const ticket = session;
  busy.value = true;
  warning.value = "";
  try {
    if (op === "diagnosis") await invoke("show_logs", { id: m.id, diagnosis: true });
    else if (op === "logs") await invoke("show_logs", { id: m.id });
    else await invoke("action", { id: m.id, op, instance: instances.value[m.id] });
    if (ticket === session && prefs.value!.hideSuccess) await dismiss();
  } catch (e) {
    if (ticket === session) warning.value = String(e);
  } finally {
    if (ticket === session) {
      busy.value = false;
      ready.value = false;
      void refresh(ticket);
    }
  }
}
function move(n: number) {
  const len = results.value.length;
  if (!len) return;
  if (selected.value < 0) selected.value = n > 0 ? 0 : len - 1;
  else selected.value = (selected.value + n + len) % len;
}
function onShellKeydown(e: KeyboardEvent) {
  if (e.isComposing) return;
  if (e.key === "Escape") {
    void dismiss();
  } else if (e.key === "ArrowDown") {
    e.preventDefault();
    move(1);
  } else if (e.key === "ArrowUp") {
    e.preventDefault();
    move(-1);
  }
}
function onSearchEnter(e: KeyboardEvent) {
  if (e.isComposing) return;
  e.preventDefault();
  if (e.repeat) return;
  void run(results.value[selected.value], e.shiftKey ? "stop" : undefined);
}
watch(query, () => {
  selected.value = 0;
  warning.value = "";
});
watch([selected, results], () =>
  nextTick(() =>
    document.querySelector(".hit")?.scrollIntoView({ block: "nearest" }),
  ),
);
window.addEventListener("quick-open", open);
window.addEventListener("blur", () => { if (prefs.value!.hideBlur) invalidate(); });
watch(prefs, () => {
  if (document.hasFocus()) {
    open();
  } else if (items.value.length) {
    const id = results.value[selected.value]?.id;
    items.value = sorted(items.value);
    if (id) selected.value = results.value.findIndex((m) => m.id === id);
    else selected.value = results.value.length ? 0 : -1;
  }
});
onMounted(() => {
  if (document.hasFocus()) void open();
});
setInterval(() => {
  if (session && document.hasFocus() && !busy.value) {
    if (items.value.length) void refresh(session);
    else void load(session);
  }
}, 1200);
</script>
<template>
  <div
    class="quick shell"
    :data-theme="theme"
    @keydown="onShellKeydown"
  >
    <div class="search-bar"
      ><Search /><input
        ref="input"
        v-model="query"
        aria-label="搜索项目、应用或端口"
        placeholder="搜索项目、应用或端口"
        @keydown.enter="onSearchEnter"
      /><kbd>{{ shortcutLabel }}</kbd><button title="设置" @click.prevent="openSettings"><Settings /></button></div
    >
    <div class="matches">
      <button
        v-for="(m, i) in results"
        :key="m.id"
        :class="{ hit: i === selected }"
        :disabled="busy || !ready || !states[m.id] || states[m.id] === '处理中'"
        @mousedown.prevent
        @click="run(m)"
        :title="m.id"
      >
        <PanelTop />
        <div>
          <b>{{ label(m) }} · {{ baseName(m.id) }}</b>
          <small class="identity">
            <span class="parent"><bdi>{{ middlePath(m) }}</bdi></span>{{ formatPort(m.port) }}
            <span v-if="failures[m.id]" class="red">· {{ failures[m.id] }}</span>
          </small>
        </div>
        <span>{{ states[m.id] }}</span
        ><template v-if="!active(m)"><Play />启动</template>
        <template v-else-if="prefs!.runningAction === 'logs'"><Terminal />日志</template>
        <template v-else-if="prefs!.runningAction === 'browser'"><Globe />网页</template>
        <template v-else><RotateCw />重启</template>
      </button>
      <p v-if="!results.length">
        {{ items.length ? "没有匹配的应用" : "正在等待主窗口扫描项目…" }}
      </p>
    </div>
    <footer :class="{ red: loadError || warning }">
      <template v-if="loadError || warning">{{ loadError || warning }}</template>
      <template v-else>{{
        busy
          ? "处理中…"
          : selected < 0
            ? "列表已更新，请重新选择"
            : "↑ ↓ 选择　 ↵ 执行　 Esc 收起"
      }}</template><button
        v-if="results[selected] && failures[results[selected]!.id]"
        @mousedown.prevent
        @click="run(results[selected], 'diagnosis')"
      >查看诊断</button><button
        v-if="!loadError && !warning && results[selected] && active(results[selected]!)"
        @mousedown.prevent
        @click="run(results[selected], 'stop')"
      >
        <Square />停止 ⇧↵
      </button>
    </footer>
  </div>
</template>
<style scoped>
.quick {
  display: flex;
  flex-direction: column;
  border: 1px solid var(--edge);
}
.search-bar {
  display: flex;
  align-items: center;
  gap: 14px;
  padding: 18px 22px;
  color: var(--muted);
  border-bottom: 1px solid var(--edge);
}
.search-bar svg {
  width: 22px;
  height: 22px;
}
input {
  flex: 1;
  outline: none;
  color: var(--ink);
  font-size: 19px;
}
kbd {
  font: 12px -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif;
  padding: 4px 7px;
  background: var(--side);
  border-radius: 5px;
}
.matches {
  padding: 8px;
  overflow: auto;
  flex: 1;
}
.matches button {
  width: 100%;
  padding: 10px 14px;
  text-align: left;
  gap: 9px;
  color: var(--ink);
}
.matches button.hit {
  background: var(--soft);
  color: var(--accent);
}
.matches button div {
  min-width: 0;
  flex: 1;
}
.matches button svg:first-child {
  width: 21px;
  height: 21px;
  margin-right: 6px;
  color: var(--accent);
}
.matches button > span,
small {
  font-size: 12px;
  color: var(--muted);
  margin: 0 8px 0 0;
}
.identity {
  display: flex;
  white-space: nowrap;
}
.identity .red {
  flex: none;
  margin-left: 6px;
}
.identity .parent {
  margin-right: 8px;
  direction: rtl;
  text-align: left;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
footer {
  padding: 0 20px;
  height: 40px;
  overflow: auto;
}
</style>
