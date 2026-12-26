<script setup lang="ts">
import { ref, onMounted, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { Options, Tools, Kind } from "./tools";
const props = defineProps<{
  options?: Options;
  mode: "add" | "edit" | "remove";
  project: string;
  title: string;
  count: number;
  editable: boolean;
}>();
const external = props.editable;
const emit = defineEmits<{ done: [id: string, name: string]; cancel: [] }>();
const dialog = ref<HTMLDialogElement>(),
  path = ref(external ? props.project : ""),
  name = ref(props.title),
  error = ref(""),
  saving = ref(false);
onMounted(() => dialog.value?.showModal());
const kinds: Kind[] = ["jdk", "maven"];
const tools = ref<Tools>({ jdk: null, maven: null });
const changed = ref(false);
watch(
  () => props.options,
  (options) => {
    if (!changed.value)
      tools.value = {
        ...(options?.configured[props.project] ?? { jdk: null, maven: null }),
      };
  },
  { immediate: true },
);
async function browse(kind?: Kind) {
  try {
    const dir = await invoke<string | null>("pick_folder", {
      kind: kind ?? null,
    });
    if (dir) {
      if (kind) {
        tools.value[kind] = dir;
        changed.value = true;
      } else path.value = dir;
    }
  } catch (e) {
    error.value = String(e);
  }
}
async function save() {
  if (saving.value) return;
  saving.value = true;
  try {
    if (props.mode === "remove") {
      await invoke("remove_project", { key: props.project });
      emit("done", props.project, "");
      return;
    }
    const id =
      props.mode === "edit" &&
      (!external || path.value.trim() === props.project)
        ? props.project
        : await invoke<string>("add_project", {
            path: path.value.trim(),
            previous: external ? props.project : null,
            tools: changed.value ? tools.value : null,
          });
    if (props.mode === "edit" && id === props.project && changed.value) {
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
  <dialog ref="dialog" @cancel.prevent="!saving && emit('cancel')">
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
          {{ count }}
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
            /><button type="button" @click="browse()">选择目录…</button>
          </div>
        </template>
        <small v-else>项目目录　{{ project }}</small>
        <label>项目显示名称（选填）</label>
        <input v-model="name" placeholder="默认使用项目目录名" />
        <template v-if="mode === 'edit' && options">
          <template v-for="kind in kinds" :key="kind">
            <label :for="kind">{{ kind === "jdk" ? "JDK" : "Maven" }}</label>
            <div>
              <select :id="kind" v-model="tools[kind]" @change="changed = true">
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
                      .some((item) => item.path === tools[kind])
                  "
                  :value="tools[kind]"
                >
                  {{
                    options[kind][0]?.path === tools[kind]
                      ? "与全局默认一致 — "
                      : "自定义 — "
                  }}{{ tools[kind] }}
                </option>
              </select>
              <button type="button" @click="browse(kind)">选择目录…</button>
            </div>
            <small class="location">{{
              tools[kind] || options[kind][0]?.path
            }}</small>
          </template>
          <small
            >对本项目全部应用生效，已运行的应用需重启。切换 Maven
            可能改变仓库及镜像设置。</small
          >
        </template>
        <small v-if="mode === 'add' || external"
          >请选择可通过 tomcat7:run 启动的可信 Maven
          模块。同一项目下的模块共用显示名称。</small
        >
      </template>
      <span v-if="error" class="red">{{ error }}</span>
      <div class="actions">
        <button type="button" :disabled="saving" @click="emit('cancel')">
          取消
        </button>
        <button
          class="primary"
          :class="{ danger: mode === 'remove' }"
          :disabled="
            saving ||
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
