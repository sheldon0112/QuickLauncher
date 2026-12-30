import { computed, ref, nextTick, watch, type Ref } from "vue";
import type { LogRow } from "./modules";
export function useLogSearch(
  lines: Ref<LogRow[]>,
  reveal: (row: number) => void,
  container?: Ref<HTMLElement | undefined>,
) {
  const searching = ref(false),
    term = ref(""),
    findInput = ref<HTMLInputElement>(),
    hit = ref(0);
  const results = computed(() => {
    let count = 0;
    const pattern = new RegExp(
      "(" + term.value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&") + ")",
      "gi",
    );
    // 只记录每行之前的命中数，渲染时再拆分可见行。
    const offsets: number[] = [];
    if (term.value) {
      for (const line of lines.value) {
        offsets.push(count);
        count += line.text.match(pattern)?.length ?? 0;
      }
    }
    return { offsets, count, pattern };
  });
  function parts(row: number) {
    let id = results.value.offsets[row];
    return lines.value[row].text.split(results.value.pattern)
      .map((text, i) => ({ text, id: i % 2 ? ++id : 0 }));
  }
  let pending = false;
  function move(delta: number) {
    const n = results.value.count;
    if (!n) return;
    hit.value = ((hit.value - 1 + delta + n) % n) + 1;
    const { offsets } = results.value;
    let low = 0, high = offsets.length;
    while (low < high) {
      const mid = Math.floor((low + high) / 2);
      if (offsets[mid] < hit.value) low = mid + 1;
      else high = mid;
    }
    pending = true;
    reveal(low - 1);
    void nextTick(() => {
      if (!pending) return;
      const el = container?.value?.querySelector("mark.current");
      if (el) {
        pending = false;
        el.scrollIntoView({ block: "center" });
      }
    });
  }
  function centerMatch(el: Element | null) {
    if (!el || !pending) return;
    pending = false;
    void nextTick(() => el.scrollIntoView({ block: "center" }));
  }
  watch([term, lines, () => lines.value.length], () => {
    hit.value = results.value.count ? 1 : 0;
    if (!results.value.count) {
      pending = false;
      return;
    }
    move(0);
  });
  function openFind() {
    searching.value = true;
    void nextTick(() => {
      findInput.value?.focus();
      findInput.value?.select();
    });
  }
  function closeFind() {
    pending = false;
    searching.value = false;
    term.value = "";
  }
  return {
    searching,
    term,
    findInput,
    hit,
    results,
    parts,
    centerMatch,
    move,
    openFind,
    closeFind,
  };
}
