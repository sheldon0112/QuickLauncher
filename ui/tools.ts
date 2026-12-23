export type Kind = "jdk" | "maven";
export type Tools = Record<Kind, string | null>;
export type Options = Record<Kind, { path: string; version: string }[]> & {
  configured: Record<string, Tools>;
};
export function version(options: Options, key: string, kind: Kind) {
  const path = options.configured[key]?.[kind];
  const entry = path
    ? options[kind].find((o) => o.path === path)
    : options[kind][0];
  return entry?.version ?? "未找到";
}
