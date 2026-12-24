import { computed, ref, nextTick, watch, type Ref } from "vue";
import type { LogRow } from "./modules";
export function useLogSearch(
  lines: Ref<LogRow[]>,
  log: Ref<HTMLElement | undefined>,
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
    const rows = term.value
      ? lines.value.map((line) =>
          line.text
            .split(pattern)
            .map((text, i) => ({ text, id: i % 2 ? ++count : 0 })),
        )
      : [];
    return { rows, count };
  });
  function move(delta: number) {
    const n = results.value.count;
    if (!n) return;
    hit.value = ((hit.value - 1 + delta + n) % n) + 1;
    void nextTick(() =>
      log.value
        ?.querySelector("mark.current")
        ?.scrollIntoView({ block: "center" }),
    );
  }
  watch([term, lines], () => {
    hit.value = results.value.count ? 1 : 0;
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
    searching.value = false;
    term.value = "";
  }
  return {
    searching,
    term,
    findInput,
    hit,
    results,
    move,
    openFind,
    closeFind,
  };
}
