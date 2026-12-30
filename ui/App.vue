<script setup lang="ts">
import LaunchDiagnosis from "./LaunchDiagnosis.vue";
import UpdateControl from "./UpdateControl.vue";
import { useVirtualizer } from "@tanstack/vue-virtual";
import { ref, shallowReactive, computed, nextTick, watch, onUnmounted } from "vue";
import { invoke } from "@tauri-apps/api/core";
import {
  Search,
  Star,
  Folder,
  FolderOpen,
  RefreshCw,
  Sun,
  Moon,
  Monitor,
  Play,
  Square,
  RotateCw,
  Globe,
  Terminal,
  Stethoscope,
  Trash2,
  Settings,
  Pause,
  ChevronsDown,
  Copy,
  Check,
  Boxes,
  Layers,
  CodeXml,
  ChevronRight,
  Activity,
  PanelTop,
  Maximize2,
  Minimize2,
  Pencil,
  Hammer,
  Zap,
} from "lucide-vue-next";
import { Plus, ChevronUp, ChevronDown, X } from "lucide-vue-next";
import { mavenSettingsBadge, version, type Options } from "./tools";
import ScanManager from "./ScanManager.vue";
import ProjectDialog from "./ProjectDialog.vue";
import RunningDialog from "./RunningDialog.vue";
import { useLogSearch } from "./LogSearch";
import { prefs, theme, openSettings, shortcutLabel } from "./preferences";
import logo from "../logo.svg";
import {
  canOpenBrowser,
  formatModulePortOption,
  formatModuleTiming,
  formatPort,
  readAliases,
  readFavorites,
  stableRecord,
  syncPorts,
  type LogRow,
  type Module as Mod,
  type Snapshot as Snap,
  type ScanNotice,
  type ScanSettings,
  type Timing,
} from "./modules";
import {
  baseName,
  findShortcutLabel,
  isAbsPath,
  isMac,
  isPathInside,
  joinDisplayPath,
  pathSegments,
  revealLabel,
} from "./platform";
const modules = ref<Mod[]>([]),
  instances = ref<Record<string, number>>({}),
  states = ref<Snap["states"]>({}),
  timings = ref<Record<string, Timing>>({}),
  urls = ref<Record<string, string>>({}),
  now = ref(Date.now()),
  showRunning = ref(false),
  lines = ref(shallowReactive<LogRow[]>([]));
const diagnosis = ref<Snap["diagnosis"]>();
const highlighted = ref<number>();
let centerPending = false;
let locating: Snap["diagnosis"];
const history = ref(shallowReactive<LogRow[]>([]));
const overrideAllLogs = ref(false);
const effectiveLevel = computed(() =>
  overrideAllLogs.value ? "all" : prefs.value!.level,
);
const levelShortLabel = computed(() =>
  prefs.value!.level === "error" ? "仅错误" : "警告+错误",
);
const levelDescription = computed(() =>
  prefs.value!.level === "error" ? "错误日志" : "警告和错误日志",
);
function matchesLevel(row: LogRow) {
  return (
    effectiveLevel.value === "all" ||
    row.level === "red" ||
    (effectiveLevel.value === "warn" && row.level === "orange")
  );
}
function resetRows(rows: LogRow[]) {
  history.value = shallowReactive(rows);
  lines.value = shallowReactive(
    effectiveLevel.value === "all" ? rows : rows.filter(matchesLevel),
  );
}
function toggleAllLogsOverride() {
  overrideAllLogs.value = !overrideAllLogs.value;
  restoreFilter(true);
}
let nextRowId = 1,
  logEpoch: number | undefined,
  logBase = 0,
  logEnd: number | undefined;
function toLogRow(text: string): LogRow {
  const level = /ERROR|Exception|FAILURE/.test(text)
    ? "red"
    : /WARN/.test(text)
      ? "orange"
      : "";
  return { id: nextRowId++, text, level };
}
const group = (m: Mod) => m.project,
  name = (m: Mod) => baseName(m.id);
const aliases = ref<Record<string, string>>(readAliases());
const label = (p: string) =>
  aliases.value[p] || (isAbsPath(p) ? baseName(p) : p);
const project = ref(localStorage.project || ""),
  current = ref(""),
  query = ref("");
const diagnosisOpen = ref(false);
const diagnosisKey = computed(() =>
  JSON.stringify([current.value, diagnosis.value?.epoch, diagnosis.value?.stage]),
);
watch(diagnosisKey, () => {
  diagnosisOpen.value = !!diagnosis.value;
});
const favorites = ref<string[]>(readFavorites());
const renameInput = ref<HTMLInputElement>(),
  renameBtn = ref<HTMLButtonElement>(),
  findBtn = ref<HTMLButtonElement>(),
  findBar = ref<HTMLDivElement>(),
  scanManager = ref<InstanceType<typeof ScanManager>>();
const busy = ref(new Set<string>()),
  externalBusy = ref(new Set<string>()),
  clearing = ref(false),
  confirmClear = ref(false),
  loading = ref(false),
  warning = ref(""),
  logWarning = ref(""),
  large = ref(false),
  editing = ref(false),
  draft = ref("");
let clearConfirmTimer: number | undefined;
function resetClearConfirm() {
  confirmClear.value = false;
  if (clearConfirmTimer !== undefined) {
    clearTimeout(clearConfirmTimer);
    clearConfirmTimer = undefined;
  }
}
const list = computed(() =>
  modules.value.filter((m) => group(m) === project.value),
);
const projects = computed(() => [...new Set(modules.value.map(group))]);
const autoBuildDeps = computed(() => prefs.value?.autoBuildDeps ?? true);
function sidebarLabel(p: string) {
  const text = label(p);
  if (
    !isAbsPath(p) ||
    !projects.value.some((other) => other !== p && label(other) === text)
  )
    return text;
  const parent = pathSegments(p).at(-2);
  return parent ? text + " · " + parent : text;
}
const visible = computed(() =>
  projects.value.filter((p) =>
    modules.value.some(
      (m) =>
        group(m) === p &&
        (label(p) + " " + m.id)
          .toLowerCase()
          .includes(query.value.trim().toLowerCase()),
    ),
  ),
);
const sidebarCollapsed = ref<Record<string, boolean>>({});
const searchCollapsed = ref<Record<string, boolean>>({});
const collapsed = computed(() =>
  query.value.trim() ? searchCollapsed.value : sidebarCollapsed.value,
);
watch(query, () => (searchCollapsed.value = {}));
const groups = computed(() =>
  [true, false].map((star) => ({
    title: star ? "收藏" : "项目",
    items: visible.value.filter((p) => favorites.value.includes(p) === star),
  })),
);
const active = (id: string) => Object.hasOwn(instances.value, id);
const running = computed(() =>
  modules.value.filter((m) => active(m.id) || states.value[m.id] === "处理中"),
);
function inspectRunning(m: Mod) {
  showRunning.value = false;
  choose(group(m));
  select(m.id);
}
watch(
  () => [prefs.value?.defaultJdk, prefs.value?.defaultMaven],
  () => {
    if (options.value) void loadTools(true);
  },
);
function star() {
  const p = project.value;
  favorites.value = favorites.value.includes(p)
    ? favorites.value.filter((x) => x !== p)
    : [...favorites.value, p];
  localStorage.favorites = JSON.stringify(favorites.value);
}
function startRename() {
  draft.value = label(project.value);
  editing.value = true;
  void nextTick(() => {
    renameInput.value?.focus();
    renameInput.value?.select();
  });
}
function cancelRename() {
  editing.value = false;
  void nextTick(() => renameBtn.value?.focus());
}
function rename() {
  const next = draft.value.trim();
  if (next) aliases.value[project.value] = next;
  else delete aliases.value[project.value];
  localStorage.aliases = JSON.stringify(aliases.value);
  editing.value = false;
  void nextTick(() => renameBtn.value?.focus());
}
function resetLogHistory() {
  closeFind();
  resetClearConfirm();
  logWarning.value = "";
  if (menu.value?.kind === "log") menu.value = undefined;
  resetCopied();
  centerPending = false;
  highlighted.value = undefined;
  resetRows([]);
  logEpoch = undefined;
  logBase = 0;
  logEnd = undefined;
}
function resetLogView() {
  diagnosis.value = locating = undefined;
  follow.value = true;
  resetLogHistory();
}
function resetLogForEpoch() {
  // 定位造成的暂停随旧实例结束，用户主动暂停则保留。
  if (highlighted.value !== undefined) follow.value = true;
  resetLogHistory();
}
function select(id: string) {
  if (current.value !== id) {
    resetLogView();
    ++selection;
    ++request;
    current.value = id;
    void poll();
  }
}
function choose(p: string) {
  project.value = p;
  localStorage.project = p;
  editing.value = false;
  large.value = false;
  warning.value = "";
  select(list.value[0]?.id || "");
  void nextTick(() =>
    document
      .querySelector("nav .selected")
      ?.scrollIntoView({ block: "nearest" }),
  );
}
const options = ref<Options>();
const diagnostics = ref<ScanNotice[]>([]);
const settings = ref<ScanSettings>({
  roots: [],
  autoScan: true,
  ideaPath: null,
});
const defaultRoot = ref("");
const fromCache = ref(false);
type ScanResult = {
  modules: Mod[];
  warnings: ScanNotice[];
  settings: ScanSettings;
  default_root: string;
};
let toolsRequest = 0,
  scanRequest = 0,
  selection = 0,
  request = 0,
  pending = 0;
async function loadTools(refresh = false, preserve = false) {
  const ticket = ++toolsRequest;
  if (!preserve) options.value = undefined;
  try {
    const data = await invoke<Options>(
      "tool_options",
      refresh ? { refresh: true } : undefined,
    );
    if (ticket === toolsRequest) options.value = data;
  } catch (e) {
    if (ticket === toolsRequest) {
      options.value = undefined;
      warning.value = String(e);
    }
  }
}
function applyScan(result: ScanResult, cached: boolean) {
  modules.value = result.modules;
  diagnostics.value = result.warnings;
  settings.value = result.settings;
  defaultRoot.value = result.default_root;
  fromCache.value = cached;
  const selected = result.modules.find((m) => m.id === current.value);
  if (selected) {
    project.value = selected.project;
    localStorage.project = selected.project;
    void poll();
  } else if (result.modules.length || !cached || !result.settings.autoScan) {
    const p = projects.value.includes(project.value)
      ? project.value
      : projects.value[0] || "";
    choose(p);
  }
}
async function scan(startup = false, cachedOnly = false) {
  const ticket = ++scanRequest;
  loading.value = true;
  warning.value = "";
  try {
    if (startup || cachedOnly) {
      const cached = await invoke<ScanResult>("scan", { cached: true });
      if (ticket !== scanRequest) return;
      applyScan(cached, cachedOnly ? fromCache.value : true);
      if (cached.modules.length || cachedOnly || !cached.settings.autoScan) {
        void loadTools();
      }
      if (cachedOnly || !cached.settings.autoScan) return;
    }
    const result = await invoke<ScanResult>("scan", { cached: false });
    if (ticket !== scanRequest) return;
    applyScan(result, false);
    // 同一项目下的模块或 IDEA 配置也可能变化。
    void loadTools(!startup, startup);
  } catch (e) {
    if (ticket === scanRequest) warning.value = String(e);
  } finally {
    if (ticket === scanRequest) loading.value = false;
  }
}
function settingsSaved(next: ScanSettings) {
  const changed = JSON.stringify(settings.value.roots) !== JSON.stringify(next.roots);
  settings.value = next;
  if (changed || loading.value) void scan();
}
const log = ref<HTMLElement>(),
  follow = ref(true),
  copied = ref<"log" | "diagnosis">();
let copyTimer: number | undefined;
function resetCopied() {
  copied.value = undefined;
  if (copyTimer !== undefined) {
    clearTimeout(copyTimer);
    copyTimer = undefined;
  }
}
async function copyLog(text?: string, kind: "log" | "diagnosis" = "log") {
  if (text !== undefined ? !text : !history.value.length) return;
  const content = text ?? history.value.map((l) => l.text).join("\n");
  const ticket = selection;
  const epoch = logEpoch;
  try {
    await invoke("copy_text", { text: content });
    if (ticket !== selection || epoch !== logEpoch) return;
    copied.value = kind;
    if (copyTimer !== undefined) clearTimeout(copyTimer);
    copyTimer = window.setTimeout(resetCopied, 1500);
  } catch (e) {
    if (ticket === selection && epoch === logEpoch) warning.value = String(e);
  }
}
function selectedLogText() {
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || !log.value) return "";
  if (
    !log.value.contains(sel.anchorNode) ||
    !log.value.contains(sel.focusNode)
  )
    return "";
  return sel.toString();
}
function preserveSelection(e: MouseEvent) {
  if ((e.button === 2 || (isMac && e.button === 0 && e.ctrlKey)) && selectedLogText())
    e.preventDefault();
}
const updates = ref<InstanceType<typeof UpdateControl>>();
const menu = ref<{
  kind: "project" | "log" | "update";
  key: string;
  x: number;
  y: number;
  selected?: string;
  trigger?: HTMLElement | null;
}>();
const dialog = ref<{
  mode: "add" | "edit" | "remove";
  key: string;
  returnFocus?: HTMLElement | null;
}>();
function context(
  e: MouseEvent,
  kind: "project" | "log" | "update",
  projectKey?: string,
) {
  if (projectKey && loading.value) return;
  const selected = kind === "log" ? selectedLogText() : "";
  const height =
    kind === "project" ? 94 : kind === "log" ? (selected ? 132 : 94) : 56;
  menu.value = {
    kind,
    key: projectKey ?? current.value,
    x: Math.min(e.clientX, innerWidth - 184),
    y: Math.min(e.clientY, innerHeight - height),
    selected,
    trigger: e.currentTarget instanceof HTMLElement ? e.currentTarget : null,
  };
}
function copyFromMenu(text?: string) {
  menu.value = undefined;
  void copyLog(text);
}
function clearLog(id: string) {
  menu.value = undefined;
  if (id === current.value) void clearLogs(id);
}
function canClear(id = current.value) {
  return Boolean(
    id &&
      !clearing.value &&
      !busy.value.has(id) &&
      (history.value.length || diagnosis.value || logWarning.value),
  );
}
function requestToolbarClear() {
  if (!canClear()) return;
  if (!history.value.length || confirmClear.value) {
    resetClearConfirm();
    void clearLogs(current.value);
    return;
  }
  confirmClear.value = true;
  clearConfirmTimer = window.setTimeout(resetClearConfirm, 3500);
}
onUnmounted(resetClearConfirm);
function showDialog(mode: "add" | "edit" | "remove") {
  dialog.value = {
    mode,
    key: menu.value?.key || "",
    returnFocus: menu.value?.trigger ?? null,
  };
  menu.value = undefined;
}
function forget(key: string) {
  delete aliases.value[key];
  localStorage.aliases = JSON.stringify(aliases.value);
  favorites.value = favorites.value.filter((p) => p !== key);
  localStorage.favorites = JSON.stringify(favorites.value);
}
async function saved(id: string, name: string) {
  const { mode, key } = dialog.value!;
  dialog.value = undefined;
  if (mode === "remove") {
    forget(key);
    modules.value = modules.value.filter((m) => group(m) !== key);
    if (project.value === key)
      choose(visible.value[0] || projects.value[0] || "");
    await scan(false, true);
    return;
  }
  if (mode === "edit" && id === key) {
    void loadTools();
    if (name) aliases.value[key] = name;
    else delete aliases.value[key];
    localStorage.aliases = JSON.stringify(aliases.value);
    return;
  }
  const wasFavorite = favorites.value.includes(key);
  if (mode === "edit") forget(key);
  query.value = "";
  const inScanRoot =
    !isAbsPath(id) ||
    settings.value.roots.some((r) => r.enabled && isPathInside(id, r.path));
  // 工作区内重新添加可能解除 hidden 并恢复同项目其他 IDEA 模块，需要全量刷新；外部项目仅增量合并缓存。
  await scan(false, !inScanRoot);
  const m = modules.value.find((m) => m.id === id);
  if (!m) return;
  choose(group(m));
  select(id);
  if (wasFavorite && !favorites.value.includes(project.value)) star();
  if (name) {
    aliases.value[project.value] = name;
    localStorage.aliases = JSON.stringify(aliases.value);
  }
}
window.addEventListener("blur", () => {
  menu.value = undefined;
  resetClearConfirm();
});
window.addEventListener("resize", () => {
  menu.value = undefined;
  if (prefs.value?.wrap) viewport.value.measure();
});
// 按块测量换行后的实际高度，避免为每一行维护布局信息。
const blockSize = 64;
const viewport = useVirtualizer(computed(() => {
  const rows = lines.value;
  return {
    count: Math.ceil(rows.length / blockSize),
    getScrollElement: () => log.value ?? null,
    getItemKey: (i: number) => rows[i * blockSize].id,
    estimateSize: (i: number) => Math.min(blockSize, rows.length - i * blockSize) * prefs.value!.fontSize * 1.65,
    overscan: 2,
  };
}));
const blocks = computed(() => viewport.value.getVirtualItems().map((item) => {
  const start = item.index * blockSize;
  return { ...item, startRow: start, rows: lines.value.slice(start, start + blockSize) };
}));
watch(() => viewport.value.getTotalSize(), () => {
  if (log.value && follow.value && !term.value)
    log.value.scrollTop = log.value.scrollHeight;
}, { flush: "post" });
const spacers = computed(() => ({
  paddingTop: (blocks.value[0]?.start ?? 0) + "px",
  paddingBottom: Math.max(0, viewport.value.getTotalSize() - (blocks.value.at(-1)?.end ?? 0)) + "px",
}));
const { searching, term, findInput, hit, results, parts, centerMatch, move, openFind, closeFind: closeLogFind } =
  useLogSearch(lines, revealLogRow, log);
function closeFind(restoreFocus: false | "force" | "if-inside" = false) {
  const shouldRestore =
    restoreFocus === "force" ||
    (restoreFocus === "if-inside" &&
      Boolean(findBar.value?.contains(document.activeElement)));
  closeLogFind();
  if (shouldRestore) void nextTick(() => findBtn.value?.focus());
}
function onFindEnter(e: KeyboardEvent) {
  if (e.isComposing) return;
  e.preventDefault();
  move(e.shiftKey ? -1 : 1);
}
function onFindArrow(e: KeyboardEvent, delta: number) {
  if (e.isComposing) return;
  e.preventDefault();
  move(delta);
}
function revealLogRow(row: number) {
  const offset = viewport.value.getOffsetForIndex(Math.floor(row / blockSize), "center");
  if (offset) viewport.value.scrollToOffset(offset[0]);
}
watch(term, (value) => {
  if (!value && follow.value && log.value)
    log.value.scrollTop = log.value.scrollHeight;
}, { flush: "post" });
function restoreFilter(levelChanged = false) {
  locating = undefined;
  centerPending = false;
  if (levelChanged || highlighted.value !== undefined) {
    highlighted.value = undefined;
    resetRows(history.value);
  }
}
function diagnosisRowIndex(line: number): number {
  return line - logBase;
}
function locateDiagnosis() {
  const d = diagnosis.value;
  if (d?.line == null) return;
  closeFind();
  const row = diagnosisRowIndex(d.line);
  if (logEpoch !== d.epoch || row < 0 || !history.value[row]) {
    locating = d;
    follow.value = true;
    void poll();
    return;
  }
  locating = undefined;
  follow.value = false;
  lines.value = history.value;
  highlighted.value = history.value[row].id;
  centerPending = true;
  void nextTick(() => {
    if (!centerPending) return;
    revealLogRow(row);
    void nextTick(() => {
      if (!centerPending) return;
      const el = log.value?.querySelector(".diagnostic-line");
      if (el) {
        centerPending = false;
        el.scrollIntoView({ block: "center" });
      }
    });
  });
}
function centerDiagnosis(el: Element | null) {
  if (!el || !centerPending) return;
  centerPending = false;
  void nextTick(() => el.scrollIntoView({ block: "center" }));
}
watch(
  () => prefs.value!.level,
  () => {
    overrideAllLogs.value = false;
    restoreFilter(true);
  },
);
watch(() => [prefs.value!.wrap, prefs.value!.fontSize], () => {
  viewport.value.measure();
  if (log.value && follow.value && !term.value)
    log.value.scrollTop = log.value.scrollHeight;
}, { flush: "post" });
const includeLogs = computed(() =>
  follow.value && !(searching.value && term.value && history.value.length),
);
window.addEventListener("keydown", (e) => {
  if (e.isComposing) return;
  if (menu.value) {
    menu.value = undefined;
    return;
  }
  if (dialog.value || !current.value) return;
  if ((isMac ? e.metaKey : e.ctrlKey) && e.key.toLowerCase() === "f") {
    e.preventDefault();
    if (history.value.length || searching.value) openFind();
  }
  if (e.key === "Escape" && searching.value) closeFind("if-inside");
});
function updateFollow() {
  if ((searching.value && term.value) || highlighted.value !== undefined) return;
  const el = log.value;
  if (!el || el.scrollHeight <= el.clientHeight) return;
  const atBottom = el.scrollHeight - el.clientHeight - el.scrollTop <= 2;
  if (follow.value === atBottom) return;
  follow.value = atBottom;
  if (atBottom) void poll();
}
function toggleFollow() {
  restoreFilter();
  closeFind();
  follow.value = !follow.value;
  if (follow.value) {
    if (log.value) log.value.scrollTop = log.value.scrollHeight;
    void poll();
  }
}
async function poll() {
  const id = current.value;
  if (!id) return;
  const ticket = ++request;
  pending = ticket;
  try {
    const requestedLogs = includeLogs.value;
    const s = await invoke<Snap>("snapshot", {
      includeLogs: requestedLogs,
      id,
      since: logEnd,
      epoch: logEpoch,
    });
    if (ticket !== request || id !== current.value) return;
    syncPorts(modules.value, s.ports);
    instances.value = stableRecord(instances.value, s.instances);
    states.value = stableRecord(states.value, s.states);
    timings.value = stableRecord(timings.value, s.timings ?? {}, (a, b) =>
      a.startedAt === b.startedAt && a.readyMs === b.readyMs);
    urls.value = stableRecord(urls.value, s.urls ?? {});
    if (Object.keys(timings.value).some((key) =>
      s.states[key] === "构建中" || s.states[key] === "启动中"))
      now.value = Date.now();
    diagnosis.value = s.diagnosis;
    if (locating && locating.epoch !== s.diagnosis?.epoch) locating = undefined;
    const changed = logEpoch !== undefined && s.log_epoch !== logEpoch;
    if (changed || (requestedLogs && includeLogs.value && s.log_reset && logEpoch !== undefined)) {
      resetLogForEpoch();
      if (!requestedLogs) {
        if (follow.value) void poll();
        return;
      }
    } else if (highlighted.value !== undefined && !s.diagnosis && s.states[id] !== "处理中") {
      restoreFilter();
    }
    if (!requestedLogs || !includeLogs.value) return;
    logWarning.value = s.log_error ?? "";
    if (s.log_error) { locating = undefined; return; }
    logEpoch = s.log_epoch;
    logEnd = s.log_end;
    if (s.log_reset === false) {
      if (!s.lines.length) return;
      const rows = s.lines.map(toLogRow);
      if (history.value !== lines.value) history.value.push(...rows);
      lines.value.push(
        ...(effectiveLevel.value === "all" ? rows : rows.filter(matchesLevel)),
      );
    } else {
      logBase = s.log_start ?? 0;
      resetRows(s.lines.map(toLogRow));
    }
    if (
      locating &&
      s.diagnosis?.line != null &&
      logEpoch === s.diagnosis.epoch &&
      diagnosisRowIndex(s.diagnosis.line) >= 0 &&
      history.value[diagnosisRowIndex(s.diagnosis.line)]
    ) {
      locateDiagnosis();
      return;
    }
    await nextTick();
    const el = log.value;
    if (
      el &&
      ticket === request &&
      follow.value &&
      !term.value &&
      id === current.value
    )
      el.scrollTop = el.scrollHeight;
    if (s.log_more && ticket === request && includeLogs.value && !document.hidden)
      void poll();
  } catch (e) {
    if (ticket === request) warning.value = String(e);
  } finally {
    if (pending === ticket) pending = 0;
  }
}
async function openExternal(
  op: "idea" | "folder" | "browser",
  id = current.value,
) {
  if (!id) return;
  const key = `${op}:${id}`;
  if (externalBusy.value.has(key)) return;
  if (op === "browser" && !canOpenBrowser(states.value[id], urls.value[id], busy.value.has(id))) {
    return;
  }
  externalBusy.value.add(key);
  warning.value = "";
  const ticket = selection;
  const isCurrent = id === current.value;
  try {
    await invoke("action", { op, id });
  } catch (e) {
    if (!isCurrent) warning.value = `${baseName(id)}：${String(e)}`;
    else if (ticket === selection) warning.value = String(e);
  } finally {
    externalBusy.value.delete(key);
  }
}
async function clearLogs(id = current.value) {
  if (!canClear(id)) return;
  clearing.value = true;
  resetClearConfirm();
  warning.value = "";
  const ticket = selection;
  ++request;
  pending = 0;
  try {
    await invoke("action", { op: "clear", id, instance: instances.value[id] });
    if (ticket === selection && id === current.value) {
      resetLogView();
    }
  } catch (e) {
    if (ticket === selection) warning.value = String(e);
  } finally {
    clearing.value = false;
    if (id === current.value) await poll();
  }
}
async function run(
  op: "start" | "stop" | "restart",
  id = current.value,
  buildDeps?: boolean,
) {
  if (!id || busy.value.has(id)) return;
  busy.value.add(id);
  warning.value = "";
  if (op !== "stop") select(id);
  const isCurrent = id === current.value;
  // 操作只随选择切换失效，普通快照不会取消同一模块的操作反馈。
  const ticket = selection;
  if (isCurrent) {
    ++request;
    pending = 0;
  }
  try {
    await invoke(
      "action",
      buildDeps === undefined
        ? { op, id, instance: instances.value[id] }
        : { op, id, instance: instances.value[id], buildDeps },
    );
    if (ticket === selection && (op === "start" || op === "restart")) {
      resetLogView();
    }
  } catch (e) {
    if (!isCurrent) warning.value = `${baseName(id)}：${String(e)}`;
    else if (ticket === selection) warning.value = String(e);
  } finally {
    busy.value.delete(id);
    await poll();
  }
}
window.addEventListener("check-update", () => void updates.value?.check(true));
window.addEventListener("show-logs", (event) => {
  const { detail } = event as CustomEvent<string | { id: string; diagnosis: boolean }>;
  const id = typeof detail === "string" ? detail : detail.id;
  const target = modules.value.find(m => m.id === id);
  dialog.value = undefined;
  showRunning.value = false;
  scanManager.value?.close();
  menu.value = undefined;
  editing.value = false;
  if (!target) {
    warning.value = "应用列表已变化，请重新扫描";
    return;
  }
  warning.value = "";
  if (project.value !== target.project) {
    project.value = target.project;
    localStorage.project = target.project;
    void nextTick(() =>
      document
        .querySelector("nav .selected")
        ?.scrollIntoView({ block: "nearest" }),
    );
  }
  large.value = true;
  if (current.value === target.id) {
    if (typeof detail !== "string" && detail.diagnosis) diagnosisOpen.value = true;
    void poll();
  } else {
    select(target.id);
  }
});
void scan(true);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && current.value && !busy.value.has(current.value) && !pending)
    void poll();
});
setInterval(() => {
  if (!document.hidden && !busy.value.has(current.value) && !pending) void poll();
}, 1000);
</script>
<template>
  <div
    class="shell"
    :data-theme="theme"
    @pointerdown="menu = undefined; resetClearConfirm()"
    @wheel="menu = undefined"
  >
    <RunningDialog
      v-if="showRunning"
      :items="running"
      :states="states"
      :instances="instances"
      :timings="timings"
      :urls="urls"
      :busy="busy"
      :now="now"
      :label-of="sidebarLabel"
      @close="showRunning = false"
      @inspect="inspectRunning"
      @refresh="void poll()"
    />
    <ProjectDialog
      v-if="dialog"
      :options="options"
      :mode="dialog.mode"
      :project="dialog.key"
      :title="label(dialog.key)"
      :editable="modules.some((m) => m.project === dialog?.key && m.editable)"
      :module-ids="modules.filter((m) => group(m) === dialog?.key).map((m) => m.id)"
      :return-focus="dialog.returnFocus"
      @done="saved"
      @cancel="dialog = undefined"
    />
    <div
      v-if="menu"
      class="project-menu"
      :style="{ left: menu.x + 'px', top: menu.y + 'px' }"
      @pointerdown.stop
      @contextmenu.prevent
    >
      <button
        v-if="menu.kind === 'update'"
        :disabled="updates?.busy"
        @click="menu = undefined; updates?.check(true)"
      >
        <RefreshCw />检查更新
      </button>
      <template v-else-if="menu.kind === 'log'">
        <button v-if="menu.selected" @click="copyFromMenu(menu.selected)">
          <Copy />复制选中内容
        </button>
        <button :disabled="!history.length" @click="copyFromMenu()">
          <Copy />复制全部日志
        </button>
        <button :disabled="!canClear(menu.key)" @click="clearLog(menu.key)">
          <Trash2 />清屏
        </button>
      </template>
      <template v-else>
        <button @click="showDialog('edit')"><Pencil />编辑项目</button>
        <button class="red" @click="showDialog('remove')">
          <Trash2 />删除项目
        </button>
      </template>
    </div>
    <aside>
      <UpdateControl ref="updates" @contextmenu="context($event, 'update')"><img :src="logo" width="35" />QuickLauncher</UpdateControl>
      <label class="search"
        ><Search /><input
          v-model="query"
          placeholder="搜索项目或应用"
          type="search"
          @keydown.enter="!$event.isComposing && visible[0] && choose(visible[0])"
      /></label>
      <button
        class="add-project"
        @click="showDialog('add')"
        :disabled="loading"
      >
        <Plus />添加项目
      </button>
      <nav>
        <template v-for="g in groups" :key="g.title">
          <button
            v-if="g.items.length"
            class="group-toggle"
            :aria-expanded="!collapsed[g.title]"
            @click="collapsed[g.title] = !collapsed[g.title]"
          >
            <ChevronRight v-if="collapsed[g.title]" /><ChevronDown v-else />
            <span>{{ g.title }}</span><small>{{ g.items.length }}</small>
          </button>
          <button
            v-for="p in g.items"
            v-show="!collapsed[g.title]"
            :key="p"
            :title="p"
            :class="{ selected: project === p }"
            @click="choose(p)"
            @contextmenu.prevent="context($event, 'project', p)"
          >
            <Star v-if="favorites.includes(p)" fill="currentColor" /><Folder
              v-else
              fill="currentColor"
            /><span>{{ sidebarLabel(p) }}</span
            ><i v-if="running.some((m) => group(m) === p)" class="green" />
          </button>
        </template>
        <p v-if="!visible.length">
          {{ loading ? "正在扫描…" : "没有匹配的项目" }}
        </p>
      </nav>
      <footer>
        <button title="设置" style="margin-left:0" @click="openSettings"><Settings /></button>
        <button
          class="running-btn"
          :class="{ active: running.length > 0 }"
          :disabled="!running.length"
          :title="running.length ? '查看运行中服务总览' : '当前没有运行中的服务'"
          @click="running.length && (showRunning = true)"
        >
          <Activity />{{ running.length }} 个活动进程
        </button>
        <small v-if="fromCache">{{ loading ? "后台刷新中" : "缓存" }}</small>
        <button title="重新扫描" :disabled="loading" @click="scan()">
          <RefreshCw :class="{ spin: loading }" />
        </button>
      </footer>
    </aside>
    <main>
      <div class="bar">
        <Boxes /> 本地项目 <ChevronRight /> {{ modules.length }} 个应用
        <ScanManager
          ref="scanManager"
          v-model="diagnostics"
          :loading="loading"
          :settings="settings"
          :default-root="defaultRoot"
          @saved="settingsSaved"
        />
        <button class="quick-open" title="快捷启动" @click="invoke('quick')">
          <Search /> 快捷启动　{{ shortcutLabel }}
        </button>
        <div class="themes">
          <button
            v-for="(icon, t) in { auto: Monitor, light: Sun, dark: Moon }"
            :key="t"
            :title="t === 'auto' ? '跟随系统' : t === 'light' ? '浅色' : '深色'"
            :class="{ on: theme === t }"
            @click="theme = t"
          >
            <component :is="icon" />
          </button>
        </div>
      </div>
      <div v-if="warning" class="warn">
        {{ warning }} <button @click="warning = ''">关闭</button>
      </div>
      <div v-if="logWarning" class="warn">{{ logWarning }}</div>
      <template v-if="current">
        <section v-if="!large">
          <div class="heading">
            <h1 v-if="!editing" :title="project">{{ label(project) }}</h1>
            <form v-else @submit.prevent="rename">
              <input
                ref="renameInput"
                v-model="draft"
                placeholder="留空恢复目录名"
                @keydown.enter="$event.isComposing && $event.preventDefault()"
                @keydown.esc.stop="!$event.isComposing && cancelRename()"
              /><button>保存</button>
            </form>
            <button
              ref="renameBtn"
              title="设置项目别名"
              @click="startRename"
            >
              <Pencil />
            </button>
            <button
              title="收藏项目"
              :class="{ gold: favorites.includes(project) }"
              @click="star"
            >
              <Star
                :fill="favorites.includes(project) ? 'currentColor' : 'none'"
              />
            </button>
            <button
              class="idea"
              title="在 IntelliJ IDEA 中打开"
              :disabled="externalBusy.has('idea:' + current)"
              @click="openExternal('idea')"
            >
              <CodeXml /> 打开 IDEA
            </button>
          </div>
          <div class="path">
            {{
              isAbsPath(project)
                ? project
                : joinDisplayPath(defaultRoot, project)
            }}
          </div>
          <div class="sub">
            <Layers /> 应用 <small>{{ list.length }}</small>
            <button
              v-if="options"
              class="environment"
              title="编辑项目启动环境，下次启动生效"
              @click="dialog = { mode: 'edit', key: project }"
            >
              JDK {{ version(options, project, "jdk") }}　·　Maven
              {{ version(options, project, "maven")
              }}<template v-if="mavenSettingsBadge(options, project, current)"
                >　·　{{ mavenSettingsBadge(options, project, current) }}</template
              >
              <Pencil />
            </button>
          </div>
          <article
            v-for="m in list"
            :key="m.id"
            :class="{ focus: current === m.id }"
            @click="select(m.id)"
            :title="m.id"
          >
            <div class="icon">
              <PanelTop />
            </div>
            <div class="desc">
              <b>{{ name(m) }}</b>
              <div>
                <i
                  :class="{
                    green: states[m.id] === '运行中',
                    orange: states[m.id] === '启动中' || states[m.id] === '构建中',
                    red: states[m.id]?.includes('异常') || states[m.id] === '停止失败' || states[m.id] === '进程组残留',
                  }"
                />{{ states[m.id] || "已停止" }}
                <small
                  v-if="formatModuleTiming(states[m.id], timings[m.id], now)"
                  class="timing"
                  >· {{ formatModuleTiming(states[m.id], timings[m.id], now) }}</small
                >
                <code>{{ formatPort(m.port) }}</code>
              </div>
            </div>
            <button
              :title="revealLabel"
              :disabled="externalBusy.has('folder:' + m.id)"
              @click.stop="openExternal('folder', m.id)"
            >
              <FolderOpen />
            </button>
            <button
              title="打开浏览器"
              :disabled="!canOpenBrowser(states[m.id], urls[m.id], busy.has(m.id) || externalBusy.has('browser:' + m.id))"
              @click.stop="openExternal('browser', m.id)"
            >
              <Globe />
            </button>
            <button
              :title="
                autoBuildDeps
                  ? active(m.id) ? '跳过依赖直接重启' : '跳过依赖直接启动'
                  : active(m.id) ? '构建依赖并重启' : '构建依赖并启动'
              "
              :disabled="!prefs || busy.has(m.id) || states[m.id] === '处理中'"
              @click.stop="run(active(m.id) ? 'restart' : 'start', m.id, !autoBuildDeps)"
            >
              <Zap v-if="autoBuildDeps" /><Hammer v-else />
            </button>
            <button
              v-if="active(m.id)"
              title="重启"
              :disabled="busy.has(m.id) || states[m.id] === '处理中'"
              @click.stop="run('restart', m.id)"
            >
              <RotateCw />
            </button>
            <button
              class="primary"
              :class="{ stop: active(m.id) }"
              :disabled="busy.has(m.id) || states[m.id] === '处理中'"
              @click.stop="run(active(m.id) ? 'stop' : 'start', m.id)"
            >
              <Square v-if="active(m.id)" fill="currentColor" /><Play
                v-else
                fill="currentColor"
              />{{ busy.has(m.id) || states[m.id] === '处理中' ? "处理中" : active(m.id) ? "停止" : "启动" }}
            </button>
          </article>
        </section>
        <div class="console" :class="{ large }">
          <div class="tools">
            <Terminal />运行日志
            <select
              :value="current"
              @change="select(($event.target as HTMLSelectElement).value)"
            >
              <option v-for="m in list" :key="m.id" :value="m.id">
                {{ formatModulePortOption(name(m), m.port) }}
              </option>
            </select>
            <button
              v-if="prefs!.level !== 'all'"
              class="filter-pill"
              :class="{ blue: overrideAllLogs }"
              :title="overrideAllLogs ? `点击恢复「${levelShortLabel}」筛选` : `当前筛选：${levelShortLabel}，点击临时显示全部日志`"
              @click="toggleAllLogsOverride"
            >
              {{ overrideAllLogs ? "已显示全部" : levelShortLabel }}
            </button>
            <button
              title="启动诊断"
              :aria-expanded="diagnosisOpen"
              :class="{ blue: diagnosisOpen }"
              @click="diagnosisOpen = !diagnosisOpen"
            >
              <Stethoscope />诊断
            </button>
            <button
              ref="findBtn"
              :title="`搜索日志 ${findShortcutLabel}`"
              :disabled="!history.length && !searching"
              :class="{ blue: searching }"
              @click="openFind"
            >
              <Search />
            </button>
            <button
              :title="follow ? '暂停跟随' : '跟随最新日志'"
              :aria-pressed="!follow"
              :disabled="!history.length && follow"
              :class="{ blue: !follow }"
              @click="toggleFollow"
            >
              <Pause v-if="follow" /><ChevronsDown v-else />
            </button>
            <button
              :title="copied === 'log' ? '已复制日志' : '复制全部日志'"
              :disabled="!history.length"
              :class="{ blue: copied === 'log' }"
              @click="copyLog()"
            >
              <Check v-if="copied === 'log'" /><Copy v-else />
            </button>
            <button title="切换大小" @click="large = !large">
              <Minimize2 v-if="large" /><Maximize2 v-else />
            </button>
            <span class="tools-sep" aria-hidden="true" />
            <button
              :title="confirmClear ? '再次点击确认清空日志' : '清空日志'"
              :disabled="!canClear()"
              :class="{ 'confirm-clear': confirmClear }"
              @pointerdown.stop
              @click="requestToolbarClear"
            >
              <Trash2 />{{ confirmClear ? "确认？" : "" }}
            </button>
          </div>
          <LaunchDiagnosis
            v-if="diagnosis"
            :key="diagnosisKey"
            v-model:expanded="diagnosisOpen"
            :report="diagnosis"
            :running="states[current] === '运行中'"
            :busy="busy.has(current) || states[current] === '处理中'"
            :environment="!!options"
            @locate="locateDiagnosis"
            :copied="copied === 'diagnosis'"
            @copy="copyLog($event, 'diagnosis')"
            @idea="openExternal('idea')"
            @environment="dialog = { mode: 'edit', key: project }"
            @retry="(build) => run(active(current) ? 'restart' : 'start', current, build)"
          />
          <div v-else-if="diagnosisOpen" class="diagnosis-hint" role="status">
            暂无失败诊断。启动失败或进程意外退出时，将自动显示原因和处理建议。
          </div>
          <div v-if="searching" ref="findBar" class="findbar">
            <input
              ref="findInput"
              v-model="term"
              placeholder="搜索日志"
              @keydown.enter="onFindEnter"
              @keydown.up="onFindArrow($event, -1)"
              @keydown.down="onFindArrow($event, 1)"
            />
            <span>{{ hit }} / {{ results.count }}</span>
            <button title="上一个" :disabled="!results.count" @click="move(-1)">
              <ChevronUp />
            </button>
            <button title="下一个" :disabled="!results.count" @click="move(1)">
              <ChevronDown />
            </button>
            <button title="关闭搜索" @click="closeFind('force')"><X /></button>
          </div>
          <div
            class="output"
            :style="{ fontSize: prefs!.fontSize + 'px', whiteSpace: prefs!.wrap ? 'pre-wrap' : 'pre' }"
            ref="log"
            @scroll="updateFollow"
            @mousedown="preserveSelection"
            @contextmenu.prevent="context($event, 'log')"
          >
            <div v-if="!lines.length" class="empty">
              <template v-if="history.length">
                <Terminal />
                <span>当前仅显示{{ levelDescription }}，没有符合筛选条件的日志（已隐藏 {{ history.length }} 行）</span>
                <button class="empty-action" @click="toggleAllLogsOverride">
                  临时显示全部
                </button>
              </template>
              <template v-else>
                <Terminal />等待应用输出
              </template>
            </div>
            <div v-else :style="spacers">
              <div
                v-for="block in blocks"
                :key="block.rows[0].id"
                :data-index="block.index"
                :ref="(el) => viewport.measureElement(el as HTMLElement | null)"
              >
                <div
                  v-for="(line, i) in block.rows"
                  :key="line.id"
                  :ref="line.id === highlighted ? (el) => centerDiagnosis(el as Element | null) : undefined"
                  :class="[prefs!.highlight && line.level, { 'diagnostic-line': highlighted === line.id }]"
                >
                  <template v-if="term"
                    ><template v-for="(part, j) in parts(block.startRow + i)" :key="j"
                      ><mark
                        v-if="part.id"
                        :ref="(el) => part.id === hit && centerMatch(el as Element | null)"
                        :class="{ current: part.id === hit }"
                      >{{
                        part.text
                      }}</mark
                      ><template v-else>{{ part.text }}</template></template
                    ></template
                  ><template v-else>{{ line.text }}</template>
                </div>
              </div>
            </div>
          </div>
        </div>
      </template>
      <p v-else>
        {{ loading ? "正在读取 IDEA 运行配置…" : fromCache ? "暂无缓存，请点击左下角重新扫描或手动添加项目" : "未发现可启动的 Maven 应用" }}
      </p>
    </main>
  </div>
</template>
