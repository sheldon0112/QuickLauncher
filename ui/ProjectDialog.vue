<script setup lang="ts">
import { computed, ref, onMounted, onUnmounted, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { baseName, createFocusRestorer, samePath } from "./platform";
import { type Options, type Tools, type Kind } from "./tools";
const props = defineProps<{
  options?: Options;
  mode: "add" | "edit" | "remove";
  project: string;
  title: string;
  moduleIds: string[];
  editable: boolean;
  returnFocus?: HTMLElement | null;
}>();
const external = props.editable;
const emit = defineEmits<{ done: [id: string, name: string]; cancel: [] }>();
const dialog = ref<HTMLDialogElement>(),
  path = ref(external ? props.project : ""),
  name = ref(props.title),
  error = ref(""),
  saving = ref(false),
  picking = ref(false);
const focus = createFocusRestorer();
onMounted(() => {
  focus.capture(props.returnFocus);
  dialog.value?.showModal();
});
onUnmounted(() => focus.restore());
const kinds: Kind[] = ["jdk", "maven"];
const tools = ref<Tools>({ jdk: null, maven: null, maven_settings: null });
const rememberedSettings = ref<string | null>(null);
const changed = new Set<keyof Tools>();
const automatic = computed(() => {
  const paths = new Set(props.moduleIds.map((id) => props.options?.ideaSettings?.[id]));
  if (paths.size > 1) return {
    label: "自动（按应用）",
    detail: "各应用分别使用 IDEA 配置，未指定时使用 Maven 默认配置",
  };
  const [path] = paths;
  return path
    ? { label: `自动（IDEA） — ${baseName(path)}`, detail: `IDEA 自动识别：${path}` }
    : { label: "默认（Maven 用户/全局配置）", detail: "自动读取 ~/.m2/settings.xml 或 Maven conf/settings.xml" };
});
function normalizeToolChoice(options: Options | undefined, kind: Kind, value: string | null | undefined): string | null {
  if (!value) return null;
  // 与下拉非默认项路径等价时对齐到选项精确值，避免 Windows 大小写/斜杠差异令 <select> 显示空白。
  return options?.[kind].slice(1).find((item) => samePath(item.path, value))?.path ?? value;
}
watch(
  () => props.options,
  (options) => {
    const saved = options?.configured[props.project];
    for (const kind of kinds) {
      if (!changed.has(kind)) {
        tools.value[kind] = normalizeToolChoice(options, kind, saved?.[kind]);
      } else {
        tools.value[kind] = normalizeToolChoice(options, kind, tools.value[kind]);
      }
    }
    if (!changed.has("maven_settings")) {
      tools.value.maven_settings = saved?.maven_settings ?? null;
      rememberedSettings.value = tools.value.maven_settings;
    }
  },
  { immediate: true },
);
async function browse(kind?: Kind) {
  if (picking.value || saving.value) return;
  picking.value = true;
  try {
    const dir = await invoke<string | null>("pick_folder", {
      kind: kind ?? null,
    });
    if (dir) {
      if (kind) {
        tools.value[kind] = normalizeToolChoice(props.options, kind, dir);
        changed.add(kind);
      } else path.value = dir;
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    picking.value = false;
  }
}
async function browseSettings() {
  if (picking.value || saving.value) return;
  picking.value = true;
  try {
    const file = await invoke<string | null>("pick_maven_settings");
    if (file) {
      tools.value.maven_settings = file;
      rememberedSettings.value = file;
      changed.add("maven_settings");
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    picking.value = false;
  }
}
async function save() {
  if (saving.value || picking.value) return;
  saving.value = true;
  try {
    if (props.mode === "remove") {
      await invoke("remove_project", { key: props.project });
      emit("done", props.project, "");
      return;
    }
    if (changed.size && !props.options) {
      error.value = "启动环境信息不可用，请刷新后重新编辑";
      return;
    }
    const skipAdd =
      props.mode === "edit" &&
      (!external || path.value.trim() === props.project);
    const id = skipAdd
      ? props.project
      : await invoke<string>("add_project", {
          path: path.value.trim(),
          previous: external ? props.project : null,
          tools: changed.size ? tools.value : null,
        });
    if (skipAdd && changed.size) {
      await invoke("set_tools", { key: id, tools: tools.value });
    }
    emit("done", id, name.value.trim());
  } catch (e) {
    error.value = String(e);
  } finally {
    saving.value = false;
  }
}
</script>
<template>
  <dialog ref="dialog" @keydown.stop @cancel.prevent="!(saving || picking) && emit('cancel')">
    <form @submit.prevent="save">
      <h2>
        {{
          mode === "remove"
            ? "从启动器删除项目？"
            : mode === "edit"
              ? "编辑项目"
              : "添加项目"
        }}
      </h2>
      <template v-if="mode === 'remove'">
        <strong>{{ title }}</strong>
        <small>{{ project }}</small>
        <span
          >将从启动器移除该项目及其
          {{ moduleIds.length }}
          个应用。所有本地文件均会保留，可通过“添加项目”重新加入。</span
        >
      </template>
      <template v-else>
        <template v-if="mode === 'add' || external">
          <label>应用目录</label>
          <div>
            <input
              v-model="path"
              placeholder="包含 pom.xml 的绝对路径"
              required
              @keydown.enter="$event.isComposing && $event.preventDefault()"
            /><button type="button" :disabled="saving || picking" @click="browse()">选择目录…</button>
          </div>
        </template>
        <small v-else>项目目录　{{ project }}</small>
        <label>项目显示名称（选填）</label>
        <input
          v-model="name"
          placeholder="默认使用项目目录名"
          @keydown.enter="$event.isComposing && $event.preventDefault()"
        />
        <template v-if="mode === 'edit' && options">
          <template v-for="kind in kinds" :key="kind">
            <label :for="kind">{{ kind === "jdk" ? "JDK" : "Maven" }}</label>
            <div>
              <select :id="kind" v-model="tools[kind]" @change="changed.add(kind)">
                <option
                  v-for="(item, i) in options[kind]"
                  :key="item.path"
                  :value="i === 0 ? null : item.path"
                >
                  {{ i === 0 ? "默认 · " : "" }}{{ item.version }} —
                  {{ item.path }}
                </option>
                <option
                  v-if="
                    tools[kind] &&
                    !options[kind]
                      .slice(1)
                      .some((item) => samePath(item.path, tools[kind]!))
                  "
                  :value="tools[kind]"
                >
                  {{
                    options[kind][0]?.path && samePath(options[kind][0].path, tools[kind]!)
                      ? "与全局默认一致 — "
                      : "自定义 — "
                  }}{{ tools[kind] }}
                </option>
              </select>
              <button type="button" :disabled="saving || picking" @click="browse(kind)">选择目录…</button>
            </div>
            <small class="location">{{
              tools[kind] || options[kind][0]?.path
            }}</small>
          </template>
          <label for="maven-settings">Maven 配置文件</label>
          <div>
            <select
              id="maven-settings"
              v-model="tools.maven_settings"
              @change="changed.add('maven_settings')"
            >
              <option :value="null">{{ automatic.label }}</option>
              <option
                v-if="rememberedSettings"
                :value="rememberedSettings"
              >
                自定义 — {{ baseName(rememberedSettings) }}
              </option>
            </select>
            <button type="button" :disabled="saving || picking" @click="browseSettings">选择文件…</button>
          </div>
          <small class="location">{{
            tools.maven_settings || automatic.detail
          }}</small>
          <small
            >对本项目全部应用生效，已运行的应用需重启。未手动指定配置文件时自动优先读取
            IDEA 项目的 userSettingsFile；切换 Maven
            或配置可能改变仓库及镜像设置。</small
          >
        </template>
        <small v-if="mode === 'add' || external"
          >请选择可通过 tomcat7:run 启动的可信 Maven
          模块。同一项目下的模块共用显示名称。</small
        >
      </template>
      <span v-if="error" class="red">{{ error }}</span>
      <div class="actions">
        <button type="button" :disabled="saving || picking" @click="emit('cancel')">
          取消
        </button>
        <button
          class="primary"
          :class="{ danger: mode === 'remove' }"
          :disabled="
            saving ||
            picking ||
            ((mode === 'add' || (external && mode === 'edit')) && !path.trim())
          "
        >
          {{
            mode === "remove"
              ? "从启动器删除"
              : mode === "edit"
                ? "保存"
                : "添加"
          }}
        </button>
      </div>
    </form>
  </dialog>
</template>
<style scoped>
.primary.danger {
  background: #d63c38;
  color: white;
}
form {
  overflow-wrap: anywhere;
  grid-template-columns: minmax(0, 1fr);
}
dialog {
  width: 520px;
  background: var(--bg);
  color: var(--ink);
  padding: 24px;
  border: 1px solid var(--edge);
  border-radius: 16px;
  box-shadow: 0 12px 48px #0003;
}
dialog::backdrop {
  background: #0004;
}
form {
  display: grid;
  gap: 11px;
}
h2 {
  margin: 0 0 8px;
}
div {
  display: flex;
  gap: 8px;
}
select {
  border: 1px solid var(--edge);
  border-radius: 7px;
  padding: 6px;
  background: var(--side);
}
.location {
  user-select: text;
  margin-top: -6px;
}
input,
select {
  flex: 1;
  min-width: 0;
}
small {
  line-height: 1.6;
  color: var(--muted);
}
.actions {
  justify-content: flex-end;
}
</style>
