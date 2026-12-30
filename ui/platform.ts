export const isMac = /mac/i.test(navigator.platform || navigator.userAgent);

export function isAbsPath(path: string): boolean {
  return /^(?:\/|[a-zA-Z]:[\\/])/.test(path);
}

export function pathSegments(path: string): string[] {
  return path.split(/[\\/]+/).filter(Boolean);
}

export function baseName(path: string): string {
  return pathSegments(path).at(-1) ?? path;
}

export function normalizePath(path: string): string {
  const slashed = path.replace(/\\/g, "/");
  if (/^\/+$/.test(slashed)) return "/";
  if (/^[a-zA-Z]:\/+$/.test(slashed)) return slashed.slice(0, 2) + "/";
  return slashed.replace(/\/+$/, "");
}

export function samePath(a: string, b: string): boolean {
  const na = normalizePath(a);
  const nb = normalizePath(b);
  if (/^[a-zA-Z]:\//.test(na) || na.startsWith("//")) {
    return na.toLowerCase() === nb.toLowerCase();
  }
  return na === nb;
}

export function isPathInside(child: string, parent: string): boolean {
  if (samePath(child, parent)) return true;
  const nc = normalizePath(child);
  const np = normalizePath(parent);
  if (!np) return false;
  const prefix = np.endsWith("/") ? np : `${np}/`;
  if (/^[a-zA-Z]:\//.test(np) || np.startsWith("//")) {
    return nc.toLowerCase().startsWith(prefix.toLowerCase());
  }
  return nc.startsWith(prefix);
}

export function createFocusRestorer() {
  let target: HTMLElement | null = null;
  return {
    capture(fallback?: HTMLElement | null) {
      if (fallback) {
        target = fallback;
        return;
      }
      const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      target = active && active !== document.body ? active : null;
    },
    restore() {
      if (target?.isConnected && !target.hasAttribute("disabled")) {
        target.focus();
      }
      target = null;
    },
  };
}

export function joinDisplayPath(root: string, rel: string): string {
  if (!root) return "~/work/epoint_project_jy/" + rel;
  const sep = root.includes("\\") ? "\\" : "/";
  const cleanRoot = root.replace(/[\\/]+$/, "");
  const cleanRel = rel.replace(/[\\/]+/g, sep).replace(/^[\\/]+/, "");
  return `${cleanRoot}${sep}${cleanRel}`;
}

export const findShortcutLabel = isMac ? "⌘F" : "Ctrl+F";
export const revealLabel = isMac ? "在 Finder 中显示" : "在资源管理器中显示";

export function formatDuration(ms: number): string {
  const secs = Math.max(0, Math.round(ms / 1000));
  if (secs < 60) return `${secs}s`;
  return `${Math.floor(secs / 60)}m${secs % 60}s`;
}
