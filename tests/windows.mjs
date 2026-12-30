import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { readFileSync } from "node:fs";
const revealText =
  process.platform === "darwin" ? "在 Finder 中显示" : "在资源管理器中显示";
let browser;
before(async () => {
  browser = await chromium.launch({ channel: "chrome" });
});
after(async () => {
  await browser?.close();
});
async function windowFor(t, scenario) {
  const page = await browser.newPage();
  t.after(() => page.close());
  page.setDefaultTimeout(process.env.CI ? 10000 : 3000);
  await page.route("**/*", (route) => {
    const file =
      new URL(route.request().url()).pathname.slice(1) || "index.html";
    if (!/^(index.html|assets\/[\w.-]+\.(js|css))$/.test(file))
      return route.abort();
    return route.fulfill({
      body: readFileSync("dist/" + file),
      contentType: file.endsWith(".js")
        ? "text/javascript"
        : file.endsWith(".css")
          ? "text/css"
          : "text/html",
    });
  });
  await page.addInitScript((s) => {
    const items = [
      { id: "Demo/Frame", port: 9080 },
      { id: "Demo/Bidder", port: 9081 },
    ];
    for (const item of items) item.project = item.id.split("/")[0];
    window.scans = 0;
    const settings = {
      roots: [{ path: "/default", enabled: true }],
      autoScan: s !== "offline-cache",
      ideaPath: null,
    };
    let seq = 0,
      opens = 0;
    if (s === "corrupt-storage" || s === "quick-corrupt-storage") {
      localStorage.aliases = "{broken json";
      localStorage.favorites = "not-an-array";
    }
    if (s === "groups") {
      localStorage.favorites = JSON.stringify(["Demo"]);
      items.push({ id: "Other/Web", project: "Other", port: 9082 });
    }
    if (s === "win-paths" || s === "quick-win-paths") {
      items.length = 0;
      items.push(
        { id: "C:\\work\\Alpha\\Frame", project: "C:\\work\\Alpha", editable: true, port: 9080 },
        { id: "D:\\other\\Alpha\\Bidder", project: "D:\\other\\Alpha", editable: true, port: 9081 },
        { id: "/Users/alice/work/demo/web", project: "/Users/alice/work/demo", editable: true, port: 9082 },
      );
    }
    if (s === "browser-url-and-port" || s === "quick-browser-no-url") {
      items[0].port = null;
      items[1].port = 9081;
    }
    const warnings = s.startsWith("diagnostics") ? [{
      key: { path: "/demo/旧目录：web", kind: "缺少 POM" },
      detail: "检查目录", ignored: false,
    }] : [];
    if (s === "diagnostics-bulk")
      warnings.push({ key: { path: "/demo/next", kind: "目录读取失败" }, detail: "请重试", ignored: false });
    const cleared = new Set();
    let allStopped = false;
    window.calls = [];
    window.__TAURI_INTERNALS__ = {
      invoke: async (cmd, a) => {
        if (cmd === "preferences") {
          const defaults = {
            shortcut: /mac/i.test(navigator.platform) ? "Alt+Space" : "Ctrl+Alt+Space",
            silent: false, confirmExit: true, clearQuery: true, hideBlur: true,
            hideSuccess: true, scope: "all", sort: "current", runningAction: "restart",
            fontSize: 12, wrap: true, highlight: true, level: "all", autoUpdate: true,
            notifyReady: true, notifyFailure: true, notifyExit: true,
            autoBuildDeps: true,
            defaultJdk: null, defaultMaven: null,
          };
          if (a.defaults) return [defaults, false, true];
          if (s === "settings-broken" && !window.repaired) {
            throw "无法读取 /demo/settings.json，原文件已保留：JSON 语法错误";
          }
          const custom = s === "diagnosis" ? { level: "error" } : s === "preferences" ? { autoUpdate: false, level: "error", fontSize: 18, wrap: false, highlight: false }
            : s === "empty-and-filter-override" ? { level: "error" }
            : s === "manual-build-deps" ? { autoBuildDeps: false }
            : s === "quick-pref-residual" ? { scope: "running", runningAction: "logs", hideSuccess: false, clearQuery: false }
            : (s === "quick-browser-starting" || s === "quick-browser-building" || s === "quick-browser-no-url") ? { runningAction: "browser", hideBlur: false, hideSuccess: true }
            : s === "quick-sorted" ? { sort: "name" }
            : s === "settings-case-select" ? { defaultJdk: "c:\\java\\jdk-17\\", defaultMaven: null }
            : s === "settings-fallback-spaces" ? { defaultJdk: "C:\\Program Files", defaultMaven: null }
            : {};
          return [{ ...defaults, ...custom, ...window.saved }, false, true];
        }
        if (["open_settings","save_preferences","show_logs","quick","request_update_check"].includes(cmd)) {
          window.calls.push([cmd, a]);
          if (cmd === "save_preferences" && s === "settings-error") throw "快捷键不可用";
          return;
        }
        if (cmd === "dismiss") { window.dismissed = true; return; }
        if (cmd === "check_update") {
          window.checks = (window.checks || 0) + 1;
          if (s === "latest" && window.checks === 1) await new Promise((r) => (window.finish = r));
          if (s === "offline") throw "网络不可用";
          return ["0.2.0", (s === "update" || s === "update-ok") ? "0.3.0" : null];
        }
        if (cmd === "install_update") {
          window.calls.push([cmd, a]);
          if (s === "update-ok") return null;
          throw "请先停止所有服务";
        }
        if (cmd === "scan") {
          const result = { settings: structuredClone(settings), default_root: "/default", warnings: structuredClone(warnings) };
          const cached = ["First", "Second"].map((name) => ({
            id: "Cached/" + name, project: "Cached", port: null,
          }));
          if (["same-project-refresh", "refresh-failure", "draft-refresh"].includes(s) && a.cached)
            return { ...result, modules: items.slice(0, 1) };
          if (a.cached) return { ...result, modules: s.endsWith("-cache") ? cached : [] };
          window.scans++;
          if(s==="failed-cache") throw new Error("后台扫描失败");
          if (s === "warm-cache") await new Promise((r) => (window.finish = r));
          return { ...result, modules: s === "warm-cache" ? [...items,...cached] : items };
        }
        if (cmd === "add_project") {
          window.calls.push([cmd, a]);
          return a.path.startsWith("/default/")
            ? a.path.slice("/default/".length)
            : a.path;
        }
        if (cmd === "remove_project") {
          window.calls.push([cmd, a]);
          return null;
        }
        if (cmd === "pick_folder" && a.kind === "scan") return "/other";
        if (cmd === "pick_maven_settings") return "/custom/settings_override.xml";
        if (cmd === "pick_idea") return "C:\\Program Files\\JetBrains\\IntelliJ IDEA\\bin\\idea64.exe";
        if (cmd === "save_scan_settings") {
          window.calls.push([cmd, a]);
          Object.assign(settings, JSON.parse(JSON.stringify(a.settings)));
          return structuredClone(settings);
        }
        if (cmd === "scan_action") {
          window.calls.push([cmd, a]);
          if (s === "diagnostics-error") throw new Error("无法保存忽略规则");
          if (a.op === "copy" || a.op === "reveal") return null;
          for (const row of warnings) {
            if (a.keys.some((key) => key.path === row.key.path && key.kind === row.key.kind))
              row.ignored = a.op === "ignore";
          }
          return structuredClone(warnings);
        }
        if (cmd === "modules") {
          if (s === "quick-list") {
            if (!opens++) throw new Error("列表失败");
            return items;
          }
          if (s === "quick-pref-residual" || s === "quick-browser-starting" || s === "quick-browser-building" || s === "quick-browser-no-url") return items;
          if (++opens === 2) await new Promise((r) => (window.finish = r));
          return opens === 1 ? items : items.slice(1);
        }
        if (cmd === "stop_all") {
          window.calls.push([cmd, a]);
          allStopped = true;
          return 2;
        }
        if (cmd === "snapshot") {
          const n = ++seq;
          window.seq = n;
          if (s === "quick-twins") {
            const catalog = ["admin", "public"].map((dir, i) => ({
              id: `/tmp/long-path-for-quick-window/Demo/${dir}/web`, project: "Demo", port: 9080 + i,
            }));
            const map = f => Object.fromEntries(catalog.map(m => [m.id, f(m)]));
            return { catalog, ports: map(m => m.port), instances: {},
              states: map(() => "异常"), failures: map(() => "端口被占用") };
          }
          if (s === "rebuild-diagnosis") {
            return { states: { "Demo/Frame": "启动异常" }, ports: {}, instances: { "Demo/Frame": 17 },
              lines: [], diagnosis: { code: "JVM003", title: "运行时找不到类", stage: "Tomcat 启动",
              suggestions: [], causes: [], rebuild: true, epoch: 7, line: null } };
          }
          if (s === "diagnosis" || s === "quick-diagnosis" || s === "paused-diagnosis") {
            if (cleared.has(a.id) && window.failAfterClear) throw "清屏后快照失败";
            if (window.externalStart) {
              return { states: { "Demo/Frame": "运行中" }, instances: { "Demo/Frame": 19 },
                ports: {}, log_epoch: 9, log_reset: a.epoch !== 9, log_end: 1,
                lines: a.includeLogs && a.epoch !== 9 ? ["ERROR 新实例日志"] : [] };
            }
            const failed = !cleared.has("Demo/Frame") && !window.restarted;
            const show = failed && a.id === "Demo/Frame";
            const start = a.since || 0;
            const paused = s === "paused-diagnosis" && !window.failed;
            if (window.holdPage && a.includeLogs && start === 512) {
              await new Promise(resolve => window.releasePage = resolve);
            }
            const end = show ? Math.min(paused ? 512 : 1024, start + 512) : 0;
            return {
              states: { "Demo/Frame": failed ? "异常" : "已停止", "Demo/Bidder": "已停止" },
              ports: {}, instances: {},
              failures: failed ? { "Demo/Frame": "缺少配置属性" } : {},
              diagnosis: show && !paused ? { code: "APP004", title: "缺少配置属性", stage: "Tomcat 启动",
                summary: "<b>token=secret</b>", suggestions: ["请检查配置"], causes: [], epoch: 8, line: 717 } : undefined,
              lines: Array.from({length: end-start}, (_,i) => start+i === 717 ? "目标属性" : "普通输出"),
              log_more: !paused && end === 512, log_epoch: show ? 8 : 9, log_reset: !start, log_end: end,
            };
          }
  if (s === "diagnosis-evicted-base") {
            return {
              states: { "Demo/Frame": "异常" },
              ports: { "Demo/Frame": 9080 },
              instances: {},
              lines: ["line-100", "line-101", "ERROR 目标诊断行"],
              log_epoch: 3,
              log_start: 100,
              log_end: 103,
              log_reset: true,
              log_more: false,
              diagnosis: {
                code: "JVM001",
                title: "JVM 内存不足",
                stage: "运行期间",
                summary: "",
                suggestions: ["检查内存"],
                causes: [],
                epoch: 3,
                line: 102,
                restart: false,
                rebuild: false,
              },
            };
          }
  if (s === "running-overview" || s === "running-single" || s === "running-pending-stop") {
            const single = s === "running-single";
            return {
              ports: { "Demo/Frame": 9080, "Demo/Bidder": 9081 },
              states: allStopped
                ? { "Demo/Frame": "已停止", "Demo/Bidder": "已停止" }
                : single
                  ? { "Demo/Frame": "运行中", "Demo/Bidder": "已停止" }
                  : { "Demo/Frame": "运行中", "Demo/Bidder": "构建中" },
              instances: allStopped
                ? {}
                : single
                  ? { "Demo/Frame": 10 }
                  : { "Demo/Frame": 10, "Demo/Bidder": 11 },
              timings: allStopped
                ? {}
                : {
                    "Demo/Frame": { startedAt: Date.now() - 45000, readyMs: 24000 },
                    ...(single ? {} : { "Demo/Bidder": { startedAt: Date.now() - 12000, readyMs: null } }),
                  },
              urls: allStopped ? {} : { "Demo/Frame": "http://localhost:9080/frame/" },
              lines: ["运行日志"],
              log_more: false,
            };
          }
          if (s === "quick-retry" && n === 1) throw new Error("快照失败");
          const residual = s.endsWith("residual");
          if (["stale", "error"].includes(s) && n === 1) {
            await new Promise((r) => (window.finish = r));
            if (s === "error") throw new Error("旧错误");
          }
          if (s === "late-page") {
            const firstModule = a.id === "Demo/Frame";
            if (firstModule && a.since === 1)
              await new Promise((r) => (window.finish = r));
            return {
              ports: {}, states: {}, instances: {},
              lines: firstModule ? [a.since ? "旧模块尾页" : "旧模块首页"] : ["新模块"],
              log_epoch: firstModule ? 1 : 2, log_end: a.since ? 2 : 1,
              log_more: firstModule && !a.since, log_reset: !a.since,
            };
          }
          if (s === "epoch-menu") {
            const epoch = window.nextEpoch ? 2 : 1;
            if (!a.includeLogs) return { ports: {}, states: { "Demo/Frame": "运行中" },
              instances: { "Demo/Frame": epoch }, log_epoch: epoch, lines: [] };
            const reset = a.epoch !== epoch;
            const append = !reset && window.append && a.since === 1;
            return {
              ports: {}, states: { "Demo/Frame": "运行中" }, instances: { "Demo/Frame": epoch },
              lines: reset ? [epoch === 1 ? "上一实例日志" : "新实例首页"] : append ? ["同周期追加"] : [],
              log_epoch: epoch, log_reset: reset, log_end: reset ? 1 : append ? 2 : a.since,
            };
          }
          if (s === "epoch-error") {
            const old = !window.sentOld;
            window.sentOld = true;
            const failed = !old && !window.recover;
            if (window.recover) window.retry ??= a;
            return {
              ports: {}, states: { "Demo/Frame": "运行中" },
              instances: { "Demo/Frame": old ? 7 : 8 },
              lines: failed ? [] : [old ? "上一实例日志" : "新实例日志"],
              log_epoch: old ? 1 : 2, log_reset: true, log_end: failed ? 0 : 1,
              log_more: old, log_error: failed ? "读取历史日志失败" : undefined,
            };
          }
          if (s === "broken-page") {
            (window.requests ??= []).push(a);
            return {
              ports: {}, states: { "Demo/Frame": a.since ? "运行中" : "构建中" },
              instances: { "Demo/Frame": 7 }, lines: a.since ? [] : ["已加载日志"],
              log_epoch: 1, log_end: a.since ? 0 : 1, log_more: !a.since,
              log_error: a.since ? "读取历史日志失败" : undefined,
            };
          }
          if (s === "paged") {
            const start = a.since ?? 0;
            const total = window.total ?? 100000;
            const end = Math.min(total, start + 2048);
            (window.requests ??= []).push(a);
            return {
              ports: {}, states: { "Demo/Frame": "运行中" }, instances: {},
              lines: a.includeLogs === false ? [] : Array.from(
                { length: end - start }, (_, i) => "记录-" + (start + i + 1) + "#",
              ),
              log_epoch: 1, log_end: end, log_more: end < total,
              log_reset: !start,
            };
          }
          if (s === "quick-browser-starting" || s === "quick-browser-building") {
            return {
              ports: { "Demo/Frame": 9080, "Demo/Bidder": 9081 },
              instances: { "Demo/Frame": 1 },
              states: {
                "Demo/Frame": s === "quick-browser-building" ? "构建中" : "启动中",
                "Demo/Bidder": "已停止",
              },
              lines: [],
            };
          }
          if (s === "browser-url-and-port" || s === "quick-browser-no-url") {
            return {
              ports: { "Demo/Frame": null, "Demo/Bidder": 9081 },
              instances: { "Demo/Frame": 1 },
              states: { "Demo/Frame": "运行中", "Demo/Bidder": "已停止" },
              urls: window.hasUrl ? { "Demo/Frame": "http://localhost:19080/frame/" } : {},
              lines: ["INFO 启动完成"],
            };
          }
          if (s === "non-blocking-actions") {
            return {
              ports: { "Demo/Frame": 9080, "Demo/Bidder": 9081 },
              instances: { "Demo/Frame": 10, "Demo/Bidder": 11 },
              states: { "Demo/Frame": "运行中", "Demo/Bidder": "运行中" },
              urls: { "Demo/Frame": "http://localhost:9080/", "Demo/Bidder": "http://localhost:9081/" },
              lines: a.id === "Demo/Frame" ? ["Frame 正在排查的日志"] : ["Bidder 日志"],
            };
          }
          if (s === "empty-and-filter-override") {
            return {
              ports: { "Demo/Frame": 9080, "Demo/Bidder": 9081 },
              instances: {},
              states: { "Demo/Frame": "已停止", "Demo/Bidder": "已停止" },
              lines: a.id === "Demo/Frame" ? [] : ["INFO 普通信息 1", "INFO 普通信息 2"],
            };
          }
          if (s === "preferences") return {
            states: {}, ports: {}, instances: {}, lines: ["INFO 开始", "WARN 等待", "ERROR 失败"],
          };
          if (s === "delta-logs") {
            return {
              ports: { "Demo/Frame": 9080, "Demo/Bidder": 9081 },
              states: { "Demo/Frame": "运行中", "Demo/Bidder": "已停止" },
              instances: { "Demo/Frame": 1 },
              lines:
                n === 1
                  ? ["WARN 初始警告"]
                  : n === 2
                    ? ["ERROR 增量错误"]
                    : n === 3
                      ? ["重置后新日志"]
                      : [],
              log_epoch: n >= 3 ? 8 : 7,
              log_end: n >= 3 ? 1 : n >= 2 ? 2 : 1,
              log_reset: n === 1 || n === 3,
            };
          }
          if (s === "long-logs") {
            return {
              ports: { "Demo/Frame": 9080, "Demo/Bidder": 9081 },
              states: { "Demo/Frame": "运行中", "Demo/Bidder": "已停止" },
              instances: { "Demo/Frame": 1 },
              lines:
                n === 1
                  ? Array.from({ length: 500 }, (_, i) => "初始日志 " + (i + 1))
                  : n === 2
                    ? Array.from({ length: 200 }, (_, i) => "追加日志 " + (i + 501))
                    : [],
              log_epoch: 1,
              log_end: n === 1 ? 500 : 700,
              log_reset: n === 1,
            };
          }
          if (s === "static-logs" || s === "copy-error") {
            const isCleared = cleared.has(a.id);
            if (isCleared && window.failAfterClear) throw "清屏后快照失败";
            return {
              ports: { "Demo/Frame": 9080, "Demo/Bidder": 9081 },
              states: { "Demo/Frame": "已停止", "Demo/Bidder": "已停止" },
              instances: {},
              lines: isCleared
                ? []
                : n === 1
                  ? Array.from({ length: 80 }, (_, i) => "历史日志行 " + (i + 1))
                  : [],
              log_epoch: isCleared ? 2 : 1,
              log_end: isCleared ? 0 : 80,
              log_reset: isCleared || n === 1,
            };
          }
          return {
            catalog: s === "quick-cache" && n > 1 ? items.slice(1) : undefined,
            ports: {
              "Demo/Frame": s.endsWith("ports") && n > 1 ? 9090 : 9080,
              "Demo/Bidder": 9081,
            },
            states: {
              "Demo/Frame": residual ? "进程组残留" :
                s === "stale" && n === 1 ? "运行中" : "已停止",
              "Demo/Bidder": "已停止",
            },
            instances: residual || (s === "stale" && n === 1) ? { "Demo/Frame": 42 } : {},
            lines: cleared.has(a.id) ? [] : ["结果 " + n],
          };
        }
        if (cmd === "tool_options") {
          if (s === "tool") await new Promise((r) => (window.finish = r));
          if (s === "same-default-tool") {
            return {
              configured: { Demo: { jdk: "/jdk17", maven: null } },
              ideaSettings: {},
              jdk: [
                { path: "/jdk17", version: "17" },
                { path: "/jdk8", version: "8" },
              ],
              maven: [{ path: "/mvn", version: "3.9" }],
            };
          }
          if (s === "draft-refresh") {
            const fresh = window.scans > 0;
            if (fresh) await new Promise((r) => (window.finish = r));
            return {
              configured: fresh ? { Demo: { jdk: "/jdk17", maven: "/mvn39", maven_settings: "/new.xml" } } : {},
              jdk: [{ path: "/jdk", version: "8" }, { path: "/jdk11", version: "11" }, { path: "/jdk17", version: "17" }],
              maven: [{ path: "/mvn", version: "3.6" }, { path: "/mvn39", version: "3.9" }],
            };
          }
          if (s === "refresh-failure" && window.scans) {
            await new Promise((r) => (window.finish = r));
            throw new Error("刷新工具失败");
          }
          if (["same-project-refresh", "refresh-failure", "module-settings"].includes(s)) {
            return {
              configured: {},
              ideaSettings: {
                "Demo/Frame": window.scans ? "/new/frame.xml" : "/cached/old.xml",
                ...(s === "module-settings" ? { "Demo/Bidder": "/new/bidder.xml" } : {}),
              },
              jdk: [{ path: "/jdk", version: "8" }],
              maven: [{ path: "/mvn", version: "3.9" }],
            };
          }
          if (s === "idea-maven-settings") {
            return {
              configured: {},
              ideaSettings: window.scans > 0 ? Object.fromEntries(items.map(({ id }) => [id, "/work/maven/conf/settings_cqs.xml"])) : {},
              jdk: [{ path: "/default", version: "8" }],
              maven: [{ path: "/work/maven", version: "3.6.3" }],
            };
          }
          if (s === "settings-fallback-spaces") throw new Error("工具不可用");
          if (s === "settings-case-select") {
            return {
              configured: {},
              ideaSettings: {},
              jdk: [
                { path: "C:\\Java\\jdk-8", version: "8" },
                { path: "C:\\Java\\jdk-17", version: "17" },
              ],
              maven: [{ path: "C:\\Work\\Maven", version: "3.9.6" }],
            };
          }
          if (s === "project-case-select") {
            return {
              configured: { Demo: { jdk: "c:\\java\\jdk-21\\", maven: null } },
              ideaSettings: {},
              jdk: [
                { path: "C:\\Java\\jdk-8", version: "8" },
                { path: "C:\\Java\\jdk-21", version: "21" },
              ],
              maven: [{ path: "C:\\Work\\Maven", version: "3.9.6" }],
            };
          }
          if (s === "win-default-maven-settings") {
            return {
              configured: {},
              ideaSettings: { "Demo/Frame": "c:\\work\\maven\\conf\\settings.xml" },
              jdk: [{ path: "C:\\jdk8", version: "8" }],
              maven: [{ path: "C:\\Work\\Maven", version: "3.6.3" }],
            };
          }
          return {
            configured: { Demo: { jdk: "/custom", maven: null } },
            ideaSettings: {},
            jdk: [
              { path: "/default", version: "8" },
              { path: "/custom", version: "21" },
            ],
            maven: [{ path: "/m", version: "3" }],
          };
        }
        if (cmd === "copy_text") {
          window.calls.push([cmd, a]);
          if (s === "copy-error") throw new Error("写入剪贴板失败");
          return null;
        }
        if (cmd === "action" && s === "running-pending-stop" && a.op === "stop") {
          window.calls.push([cmd, a]);
          return new Promise((resolve) => {
            window.finishStop = resolve;
          });
        }
        if (cmd === "action" && s === "running-overview" && a.op === "restart")
          throw new Error("端口 9080 已被占用：java (PID 12345)");
        if (cmd === "action" && s === "diagnosis" && a.op === "start") window.restarted = true;
        if (cmd === "action" && a.op === "clear") cleared.add(a.id);
        if (cmd === "action" && s === "quick-retry") throw new Error("启动失败");
        if (cmd === "action" && s === "rescan")
          return new Promise((_, reject) => {
            window.fail = () => reject("端口冲突");
          });
        if (cmd === "action" && s === "non-blocking-actions" && ["folder", "idea"].includes(a.op)) {
          window.calls.push([cmd, a]);
          return new Promise((resolve) => {
            window.finishExternal = resolve;
          });
        }
        if (cmd === "action" && s === "non-blocking-actions" && a.op === "stop" && window.failStop) {
          window.calls.push([cmd, a]);
          throw new Error("停止进程组超时");
        }
        if (cmd === "action" && s === "non-blocking-actions" && a.op === "restart" && window.holdRestart) {
          window.calls.push([cmd, a]);
          return new Promise((resolve) => {
            window.finishRestart = resolve;
          });
        }
        if (cmd === "action" || cmd === "set_tools")
          window.calls.push([cmd, a]);
      },
    };
  }, scenario);
  await page.goto("http://localhost/" + (scenario.startsWith("quick") ? "?quick" : scenario.startsWith("settings-") ? "?settings" : ""));
  return page;
}
test("延迟读取工具时改名不会重置 JDK", async (t) => {
  const p = await windowFor(t, "tool");
  await p.locator("nav button[title]").first().click({ button: "right" });
  await p.locator(".project-menu button").first().click();
  await p.evaluate(() => window.finish());
  assert.equal(await p.locator("#jdk").inputValue(), "/custom");
  await p.locator("dialog input").fill("新项目");
  await p.locator("dialog .primary").click();
  await p.getByRole("heading", { name: "新项目" }).waitFor();
  assert.deepEqual(await p.evaluate(() => window.calls), []);
});
test("A→B→A 晚到的快照不能覆盖新内容", async (t) => {
  const p = await windowFor(t, "stale");
  await p.locator("article").last().click();
  await p.locator("article").first().click();
  await p.getByText("结果 3").waitFor();
  await p.evaluate(() => window.finish());
  assert.doesNotMatch(await p.locator(".output").innerText(), /结果 1\b/);
  assert.equal(await p.locator('button[title="重启"]').count(), 0);
});
test("重开快捷窗口等待新列表时回车无效", async (t) => {
  const p = await windowFor(t, "quick");
  await p.locator(".matches button").first().waitFor();
  await p.evaluate(() => window.dispatchEvent(new Event("quick-open")));
  await p.locator("input").press("Enter");
  assert.deepEqual(await p.evaluate(() => window.calls), []);
  await p.evaluate(() => window.finish());
  await p
    .locator(".matches button")
    .getByText(/Bidder/)
    .first()
    .waitFor();
  await p.locator("input").press("Enter");
  assert.equal(await p.evaluate(() => window.calls[0][1].id), "Demo/Bidder");
});

test("切换后忽略过期的快照错误", async (t) => {
  const p = await windowFor(t, "error");
  await p.locator("article").last().click();
  await p.locator("article").first().click();
  await p.getByText("结果 3").waitFor();
  await p.evaluate(() => window.finish());
  assert.equal(await p.getByText(/旧错误/).count(), 0);
});

test("重新扫描不能吞掉同一模块的启动错误", async (t) => {
  const p = await windowFor(t, "rescan");
  await p.getByText("结果 1").waitFor();
  await p.locator("article .primary").first().click();
  await p.locator('[title="重新扫描"]').click();
  await p.getByText("结果 2").waitFor();
  await p.evaluate(() => window.fail());
  await p.getByText("端口冲突", { exact: false }).waitFor();
});

test("切换模块再返回时忽略旧操作的错误", async (t) => {
  const p = await windowFor(t, "rescan");
  await p.getByText("结果 1").waitFor();
  await p.locator("article .primary").first().click();
  await p.locator("article").last().click();
  await p.locator("article").first().click();
  await p.evaluate(() => window.fail());
  await p.locator("article .primary:enabled").first().waitFor();
  assert.equal(await p.getByText(/端口冲突/).count(), 0);
});

test("主窗口启动后刷新端口，无需重新扫描", async (t) => {
  const p = await windowFor(t, "ports");
  await p.getByText("结果 1").waitFor();
  await p.locator("article .primary").first().click();
  await p.locator("article code").filter({ hasText: "9090" }).waitFor();
});

test("快捷窗口端口变化同步到搜索结果", async (t) => {
  const p = await windowFor(t, "quick-ports");
  await p.waitForFunction(() => window.seq >= 2);
  await p.locator("input").fill("9090");
  await p.locator(".matches button").filter({ hasText: "Frame" }).waitFor();
});

for (const scenario of ["quick-list", "quick-retry"]) {
  test(scenario + " 恢复后清除加载错误，保留操作失败", async (t) => {
    const p = await windowFor(t, scenario);
    await p.locator("footer.red").waitFor();
    await p.locator(".matches button:enabled").first().waitFor();
    assert.equal(await p.locator("footer.red").count(), 0);
    if (scenario === "quick-retry") {
      await p.locator("input").press("Enter");
      await p.getByText("启动失败").waitFor();
      const n = await p.evaluate(() => window.seq);
      await p.waitForFunction((last) => window.seq > last, n);
      assert.match(await p.locator("footer").innerText(), /启动失败/);
    }
  });
}

for (const scenario of ["residual", "quick-residual"]) {
  test(scenario + " 组长退出后仍可停止原实例", async (t) => {
    const p = await windowFor(t, scenario);
    await p.getByText("进程组残留").first().waitFor();
    if (scenario === "residual") await p.locator("article .primary").first().click();
    else await p.locator("input").press("Shift+Enter");
    assert.deepEqual(await p.evaluate(() => window.calls[0]?.[1]), {
      id: "Demo/Frame", op: "stop", instance: 42,
    });
  });
}

test("折叠收藏和项目互不影响，搜索临时显示匹配项", async (t) => {
  const p = await windowFor(t, "groups");
  const demo = p.locator('nav [title="Demo"]');
  const other = p.locator('nav [title="Other"]');
  await demo.waitFor();
  await p.locator("nav").getByText("收藏", { exact: true }).click();
  assert.equal(await demo.isVisible(), false);
  assert.equal(await other.isVisible(), true);
  await p.locator("nav").getByText("项目", { exact: true }).click();
  assert.equal(await other.isVisible(), false);
  assert.equal(await p.locator("article").count(), 2);
  await p.locator("aside input").fill("Demo");
  await demo.waitFor();
  await p.locator("aside input").fill("");
  assert.equal(await demo.isVisible(), false);
  await p.locator("nav").getByText("收藏", { exact: true }).click();
  await demo.waitFor();
});

test("历史日志损坏仍刷新状态并保留已加载日志与游标", async (t) => {
  const p = await windowFor(t, "broken-page");
  await p.locator(".warn").filter({ hasText: "读取历史日志失败" }).waitFor();
  await p.locator("article").first().getByText("运行中").waitFor();
  await p.locator(".output").getByText("已加载日志").waitFor();
  await p.waitForFunction(() => window.requests.length >= 3);
  assert.equal(await p.evaluate(() => window.requests.at(-1).since), 1);
});

test("日志右键可取消或清屏，只清除当前模块", async (t) => {
  const p = await windowFor(t, "clear");
  await p.locator("article").last().click();
  const output = p.locator(".output");
  await output.click({ button: "right" });
  const clear = p.getByRole("button", { name: "清屏", exact: true });
  await clear.waitFor();
  await p.keyboard.press("Escape");
  assert.equal(await clear.isVisible(), false);
  assert.deepEqual(await p.evaluate(() => window.calls), []);
  await p.getByTitle("暂停跟随").click();
  await output.click({ button: "right" });
  await clear.click();
  await p.getByTitle("暂停跟随").waitFor();
  await output.getByText("等待应用输出").waitFor();
  assert.deepEqual(await p.evaluate(() => window.calls), [
    ["action", { op: "clear", id: "Demo/Bidder", instance: undefined }],
  ]);
  await p.locator("article").first().click();
  await output.getByText(/结果/).waitFor();
});

test("扫描管理可定位、复制、忽略、恢复，关闭后仍能找到已忽略项", async (t) => {
  const p = await windowFor(t, "diagnostics");
  await p.getByRole("button", { name: /扫描管理/ }).click();
  const dialog = p.locator("dialog");
  await dialog.getByText("/demo/旧目录：web").waitFor();
  for (const name of [revealText, "复制路径", "忽略"]) {
    await dialog.getByRole("button", { name, exact: true }).click();
  }
  await dialog.getByText("没有待处理的扫描提示").waitFor();
  await p.keyboard.press("Escape");
  await p.getByRole("button", { name: /扫描管理/ }).click();
  await dialog.getByRole("button", { name: /已忽略/ }).click();
  await dialog.getByRole("button", { name: "恢复", exact: true }).click();
  await dialog.getByRole("button", { name: /扫描提示/ }).click();
  await dialog.getByText("/demo/旧目录：web").waitFor();
  assert.deepEqual(await p.evaluate(() => window.calls.map(([,a]) => a.op)),
    ["reveal", "copy", "ignore", "restore"]);
});

test("批量忽略后可重新扫描并全部恢复", async (t) => {
  const p = await windowFor(t, "diagnostics-bulk");
  await p.setViewportSize({width:900,height:650});
  const manage = p.getByRole("button", { name: /扫描管理/ });
  await manage.click();
  await p.getByText("全部忽略").click();
  await p.keyboard.press("Escape");
  await p.getByTitle("重新扫描").click();
  await manage.click();
  await p.getByText("没有待处理的扫描提示").waitFor();
  await p.getByRole("button", {name:/已忽略/}).click();
  await p.getByText("全部恢复").click();
  await p.getByText("没有已忽略的提示").waitFor();
  await p.getByRole("button", {name:/扫描提示/}).click();
  assert.equal(await p.locator("dialog code").count(), 2);
  assert.equal(await p.locator("dialog").evaluate(el => el.scrollWidth <= el.clientWidth), true);
});

test("忽略写入失败保留原提示并反馈错误", async (t) => {
  const p = await windowFor(t, "diagnostics-error");
  await p.getByRole("button", {name:/扫描管理/}).click();
  await p.getByRole("button", { name:"忽略", exact:true }).click();
  await p.getByText(/无法保存忽略规则/).waitFor();
  assert.equal(await p.locator("dialog code").count(), 1);
});

test("关闭启动扫描只加载缓存，手动刷新才发现新项目", async (t) => {
  const p = await windowFor(t, "offline-cache");
  await p.locator('nav [title="Cached"]').waitFor();
  assert.equal(await p.evaluate(() => window.scans), 0);
  await p.getByTitle("重新扫描").click();
  await p.locator('nav [title="Demo"]').waitFor();
  assert.equal(await p.evaluate(() => window.scans), 1);
});

test("后台刷新期间缓存可选，合并后保留用户选择", async (t) => {
  const p = await windowFor(t, "warm-cache");
  await p.locator('nav [title="Cached"]').waitFor();
  await p.locator("article").last().click();
  await p.evaluate(() => window.finish());
  await p.locator('nav [title="Demo"]').waitFor();
  assert.match(await p.locator("article.focus").innerText(), /Second/);
});

test("扫描设置可增删、停用目录并保存启动开关", async (t) => {
  const p = await windowFor(t, "settings");
  const manage = p.getByRole("button", { name: /扫描管理/ });
  await manage.click();
  await p.getByText("扫描设置").click();
  await p.getByLabel("启动时自动扫描").uncheck();
  await p.getByLabel("/default").uncheck();
  await p.getByText("添加目录", { exact: true }).click();
  await p.getByText("保存设置").click();
  await manage.click();
  await p.getByText("扫描设置").click();
  assert.equal(await p.getByLabel("启动时自动扫描").isChecked(), false);
  assert.equal(await p.getByLabel("/default").isChecked(), false);
  assert.equal(await p.getByLabel("/other").isChecked(), true);
  await p.getByTitle("移除扫描目录").last().click();
  await p.getByRole("button", { name: "选择程序…" }).click();
  await p.getByText("保存设置").click();
  await p.waitForFunction(() => window.scans === 3);
  assert.deepEqual(await p.evaluate(() => window.calls.at(-1)[1].settings), {
    roots: [{ path: "/default", enabled: false }],
    autoScan: false,
    ideaPath: "C:\\Program Files\\JetBrains\\IntelliJ IDEA\\bin\\idea64.exe",
  });
});

test("Windows 路径格式正确分组与展示", async (t) => {
  const p = await windowFor(t, "win-paths");
  await p.locator("nav").getByText("Alpha · work").waitFor();
  await p.locator("nav").getByText("Alpha · other").waitFor();
  await p.locator("article b").getByText("Frame").waitFor();
});

test("快捷窗口绝对路径保留完整父目录前缀", async (t) => {
  const p = await windowFor(t, "quick-win-paths");
  await p.locator(".matches small").filter({ hasText: "C:\\work\\Alpha" }).waitFor();
  await p.locator(".matches small").filter({ hasText: "/Users/alice/work/demo" }).waitFor();
});

test("日志搜索快捷键按平台生效", async (t) => {
  const p = await windowFor(t, "clear");
  await p.getByText("结果 1").waitFor();
  const combo = process.platform === "darwin" ? "Meta+f" : "Control+f";
  await p.keyboard.press(combo);
  await p.locator(".findbar input").waitFor();
});

test("刷新失败保留缓存并显示错误", async (t) => {
  const p = await windowFor(t, "failed-cache");
  await p.getByText(/后台扫描失败/).waitFor();
  assert.equal(await p.locator("article").count(), 2);
});

test("快捷窗口缓存目标被刷新移除后，回车不能启动另一模块", async (t) => {
  const p = await windowFor(t, "quick-cache");
  await p.locator(".matches button").filter({ hasText: "Frame" }).waitFor();
  await p.waitForFunction(() => window.seq >= 2);
  await p.locator("input").press("Enter");
  assert.deepEqual(await p.evaluate(() => window.calls), []);
  await p.locator("input").press("ArrowDown");
  await p.locator("input").press("Enter");
  assert.equal(await p.evaluate(() => window.calls[0][1].id), "Demo/Bidder");
});
test("启动检查仅提示，确认后才安装，失败可以重试", async (t) => {
  const p = await windowFor(t, "update");
  const install = p.getByText("下载、安装并重启");
  await install.waitFor();
  await p.getByTitle("关闭更新提示").click();
  await p.getByRole("button", { name: "查看新版本" }).click();
  await install.waitFor();
  assert.deepEqual(await p.evaluate(() => [window.checks, window.calls]), [1, []]);
  await install.click();
  await p.getByText(/更新失败：请先停止所有服务/).waitFor();
  assert.deepEqual(await p.evaluate(() => window.calls), [["install_update", {version: "0.3.0"}]]);
  assert.ok(await install.isEnabled());
});
test("断网时启动静默，手动检查显示错误", async (t) => {
  const p = await windowFor(t, "offline");
  await p.waitForFunction(() => window.checks === 1);
  assert.equal(await p.getByText(/网络不可用/).count(), 0);
  assert.equal(await p.locator("header button").count(), 0);
  await p.locator("header").click({ button: "right" });
  await p.getByRole("button", { name: "检查更新" }).click();
  await p.getByText(/检查失败：网络不可用/).waitFor();
});
test("检查中和已是最新版时隐藏更新图标，标题菜单可复查", async (t) => {
  const p = await windowFor(t, "latest");
  await p.waitForFunction(() => window.checks === 1);
  const icon = p.locator("header button");
  assert.equal(await icon.count(), 0);
  await p.evaluate(() => window.finish());
  await p.locator("header").click({ button: "right" });
  await p.getByRole("button", { name: "检查更新" }).click();
  await p.getByText("v0.2.0 已是最新版").waitFor();
  assert.equal(await icon.count(), 0);
});

test("后台扫描期间可打开扫描设置保存 IDEA 路径并继续完成扫描", async (t) => {
  const p = await windowFor(t, "warm-cache");
  await p.locator('nav [title="Cached"]').waitFor();
  await p.getByRole("button", { name: /扫描管理/ }).click();
  await p.getByText("扫描设置").click();
  await p.getByRole("button", { name: "选择程序…" }).click();
  await p.getByText("保存设置").click();
  // settingsSaved 在 loading 期间会重新触发一次 scan，finish 解除挂起后完成刷新
  await p.evaluate(() => window.finish());
  await p.locator('nav [title="Demo"]').waitFor();
  assert.equal(await p.evaluate(() => window.scans), 2);
});

test("手动添加外部项目不触发全量扫描，添加工作区内项目触发全量刷新", async (t) => {
  const p = await windowFor(t, "offline-cache");
  await p.locator('nav [title="Cached"]').waitFor();
  assert.equal(await p.evaluate(() => window.scans), 0);
  await p.getByRole("button", { name: "添加项目" }).click();
  await p.locator("dialog[open] input").first().fill("/external/app");
  await p.locator("dialog[open] .primary").click();
  await p.locator("dialog[open]").waitFor({ state: "detached" });
  assert.equal(await p.evaluate(() => window.scans), 0);

  await p.getByRole("button", { name: "添加项目" }).click();
  await p.locator("dialog[open] input").first().fill("/default/Demo/Frame");
  await p.locator("dialog[open] .primary").click();
  await p.locator('nav [title="Demo"]').waitFor();
  assert.equal(await p.evaluate(() => window.scans), 1);
});

test("增量日志追加保留既有行、正确着色并支持 log_reset 重置", async (t) => {
  const p = await windowFor(t, "delta-logs");
  await p.locator(".output .orange").filter({ hasText: "WARN 初始警告" }).waitFor();
  await p.locator(".output .red").filter({ hasText: "ERROR 增量错误" }).waitFor();
  await p.locator(".output .orange").filter({ hasText: "WARN 初始警告" }).waitFor();
  await p.locator(".output").getByText("重置后新日志").waitFor();
  assert.equal(await p.locator(".output").getByText("WARN 初始警告").count(), 0);
});

test("无新日志时点击跟随最新日志仍会滚回底部", async (t) => {
  const p = await windowFor(t, "static-logs");
  await p.locator(".output").getByText("历史日志行 80").waitFor();
  const output = p.locator(".output");
  await output.evaluate((el) => {
    el.scrollTop = 0;
    el.dispatchEvent(new Event("scroll"));
  });
  await p.getByTitle("跟随最新日志").click();
  const atBottom = await output.evaluate(
    (el) => el.scrollHeight - el.clientHeight - el.scrollTop <= 2,
  );
  assert.equal(atBottom, true);
});

test("窗口隐藏时暂停轮询，恢复可见后立即补拉快照", async (t) => {
  const p = await windowFor(t, "static-logs");
  await p.locator(".output").getByText("历史日志行 80").waitFor();
  await p.evaluate(() => {
    Object.defineProperty(document, "hidden", {
      configurable: true,
      get: () => true,
    });
  });
  const before = await p.evaluate(() => window.seq);
  await new Promise((r) => setTimeout(r, 1300));
  assert.equal(await p.evaluate(() => window.seq), before);
  await p.evaluate(() => {
    Object.defineProperty(document, "hidden", {
      configurable: true,
      get: () => false,
    });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await p.waitForFunction((last) => window.seq > last, before);
});

test("超过 600 行增量日志仍保留初始日志内容", async (t) => {
  const p = await windowFor(t, "long-logs");
  await p.locator(".output").getByText("追加日志 700").waitFor();
  await p.locator(".output").evaluate((el) => (el.scrollTop = 0));
  await p.locator(".output").getByText("初始日志 1", { exact: true }).waitFor();
  await p.getByTitle("跟随最新日志").click();
  await p.locator(".output").getByText("追加日志 700", { exact: true }).waitFor();
});

test("日志支持工具栏和右键复制全部或选中内容，暂停图标按状态切换", async (t) => {
  const p = await windowFor(t, "static-logs");
  const output = p.locator(".output");
  await output.getByText("历史日志行 80").waitFor();

  const followBtn = p.getByTitle("暂停跟随");
  await followBtn.locator("svg.lucide-pause").waitFor();
  assert.equal(await followBtn.getAttribute("aria-pressed"), "false");
  assert.equal(await followBtn.evaluate((el) => el.classList.contains("blue")), false);

  await followBtn.click();
  const resumeBtn = p.getByTitle("跟随最新日志");
  await resumeBtn.locator("svg.lucide-chevrons-down").waitFor();
  assert.equal(await resumeBtn.getAttribute("aria-pressed"), "true");
  assert.equal(await resumeBtn.evaluate((el) => el.classList.contains("blue")), true);
  await resumeBtn.click();
  await p.getByTitle("暂停跟随").locator("svg.lucide-pause").waitFor();

  const copyBtn = p.getByTitle("复制全部日志");
  await copyBtn.click();
  await p.getByTitle("已复制日志").waitFor();
  assert.equal(await p.evaluate(() => window.calls[0][0]), "copy_text");
  assert.match(
    await p.evaluate(() => window.calls[0][1].text),
    /^历史日志行 1\n[\s\S]*\n历史日志行 80$/,
  );

  // 无选区时右键只显示复制全部日志和清屏
  await output.click({ button: "right" });
  assert.equal(await p.getByRole("button", { name: "复制选中内容", exact: true }).count(), 0);
  await p.getByRole("button", { name: "复制全部日志", exact: true }).click();
  assert.equal(await p.evaluate(() => window.calls.length), 2);

  // 选中局部日志后右键可复制选中内容
  await openSelectionMenu(output);
  await p.getByRole("button", { name: "复制选中内容", exact: true }).click();
  assert.deepEqual(await p.evaluate(() => window.calls.at(-1)), [
    "copy_text",
    { text: "历史日志行" },
  ]);

  // 清屏需二次确认，首次点击仅进入确认态，不清空日志；二次点击后清空并禁用空日志工具栏按钮
  await p.getByTitle("清空日志").click();
  await p.getByTitle("再次点击确认清空日志").waitFor();
  assert.equal(await output.getByText("历史日志行 80").count(), 1);
  await p.getByTitle("再次点击确认清空日志").click();
  await output.getByText("等待应用输出").waitFor();
  assert.equal(await p.getByTitle("复制全部日志").isDisabled(), true);
  assert.equal(await p.getByTitle("清空日志").isDisabled(), true);
});

test("清屏成功后即使快照失败也不能搜索或复制旧日志", async t => {
  const p = await windowFor(t, "static-logs");
  await p.locator(".output").getByText("历史日志行 80").waitFor();
  await p.locator('[title^="搜索日志"]').click();
  await p.getByPlaceholder("搜索日志").fill("历史日志行");
  await p.evaluate(() => window.failAfterClear = true);
  await p.getByTitle("清空日志").click();
  await p.getByTitle("再次点击确认清空日志").click();
  await p.getByText(/清屏后快照失败/).waitFor();
  assert.equal(await p.getByPlaceholder("搜索日志").count(), 0);
  assert.equal(await p.getByTitle("复制全部日志").isDisabled(), true);
  assert.equal(await p.locator(".output").getByText("历史日志行 80").count(), 0);
});

test("复制日志失败时显示错误且不标记已复制", async (t) => {
  const p = await windowFor(t, "copy-error");
  await p.locator(".output").getByText("历史日志行 80").waitFor();
  await p.getByTitle("复制全部日志").click();
  await p.getByText(/写入剪贴板失败/).waitFor();
  assert.equal(await p.getByTitle("已复制日志").count(), 0);
});

test("十万行分页、跨页搜索、暂停只读状态并按游标恢复", async (t) => {
  const p = await windowFor(t, "paged");
  const out = p.locator(".output");
  await out.getByText("记录-100000#").waitFor({ timeout: 10000 });
  assert.ok(await out.locator("div").count() < 1000);
  await p.getByTitle("暂停跟随").click();
  await p.evaluate(() => {
    window.total = 100003;
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await p.waitForFunction(() => window.requests.at(-1).includeLogs === false);
  await p.evaluate(async () => {
    for (let i = 0; i < 300; i++) {
      document.dispatchEvent(new Event("visibilitychange"));
      await scheduler.yield();
    }
  });
  assert.ok(await p.evaluate(() => window.requests.slice(-300).every(
    (a) => a.includeLogs === false && a.since === 100000,
  )));
  await p.getByTitle("复制全部日志").click();
  assert.ok(await p.evaluate(() => {
    const rows = window.calls.at(-1)[1].text.split("\n");
    return rows.length === 100000 && rows.every((row, i) => row === "记录-" + (i + 1) + "#");
  }));
  await p.getByTitle("跟随最新日志").click();
  await out.getByText("记录-100003#").waitFor();
  await p.locator('[title^="搜索日志"]').click();
  await p.getByPlaceholder("搜索日志").fill("记录-2049#");
  const checkMatch = (text) => p.waitForFunction((expected) => {
    const mark = document.querySelector(".output mark.current");
    const box = document.querySelector(".output").getBoundingClientRect();
    const rect = mark?.getBoundingClientRect();
    return mark?.textContent === expected && rect.top >= box.top && rect.bottom <= box.bottom;
  }, text);
  await checkMatch("记录-2049#");
  await p.getByPlaceholder("搜索日志").fill("记录-99999#");
  await checkMatch("记录-99999#");
  await p.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await p.waitForFunction(() => window.requests.at(-1).includeLogs === false);
  await p.keyboard.press("Escape");
  await p.getByTitle("暂停跟随").waitFor();
  await out.getByText("记录-100003#").waitFor();
});

test("分页补拉中切换模块，丢弃旧模块的尾页", async (t) => {
  const p = await windowFor(t, "late-page");
  await p.waitForFunction(() => typeof window.finish === "function");
  await p.locator("article").last().click();
  await p.locator(".output").getByText("新模块").waitFor();
  await p.evaluate(() => window.finish());
  assert.equal(await p.locator(".output").innerText(), "新模块");
});

test("设置支持录制快捷键、保存各分组偏好，主题沿用旧存储", async (t) => {
  const p = await windowFor(t, "settings-edit");
  await p.getByLabel("登录系统时自动启动").check();
  await p.getByLabel("启动时隐藏主窗口").check();
  await p.getByText("快捷启动", {exact:true}).click();
  await p.getByLabel("全局唤起快捷键").press("Control+Alt+K");
  await p.getByLabel("展示范围").selectOption("favorites");
  await p.getByLabel("排序方式").selectOption("name");
  await p.getByLabel("已运行应用的默认操作").selectOption("browser");
  await p.getByText("外观与日志", {exact:true}).click();
  await p.getByLabel("主题").selectOption("dark");
  await p.getByLabel("日志字号").fill("25");
  assert.ok(await p.getByText("保存").isDisabled());
  await p.getByLabel("日志字号").fill("15");
  await p.getByText("通知", {exact:true}).click();
  await p.getByLabel("启动成功").uncheck();
  await p.getByText("保存").click();
  await p.waitForFunction(() => window.dismissed);
  const [cmd, {value, autoStart}] = await p.evaluate(() => window.calls[0]);
  assert.equal(cmd, "save_preferences");
  assert.deepEqual([autoStart,value.silent,value.shortcut,value.scope,value.sort,value.runningAction,value.fontSize,value.notifyReady],
    [true,true,"Ctrl+Alt+K","favorites","name","browser",15,false]);
  assert.equal(await p.evaluate(() => localStorage.theme), "dark");
});

test("快捷键冲突保留草稿，恢复默认后取消不再写入", async (t) => {
  const p = await windowFor(t, "settings-error");
  await p.getByLabel("启动时隐藏主窗口").check();
  await p.getByRole("button",{name:"快捷启动"}).click();
  await p.getByLabel("全局唤起快捷键").press("Alt+K");
  await p.getByRole("button",{name:"通用"}).click();
  await p.getByText("保存").click();
  assert.equal(await p.getByRole("alert").innerText(), "快捷键不可用");
  await p.getByRole("button",{name:"快捷启动"}).click();
  await p.getByLabel("全局唤起快捷键").focus();
  await p.getByLabel("全局唤起快捷键").blur();
  assert.equal(await p.getByRole("alert").innerText(), "快捷键不可用");
  await p.getByRole("button",{name:"通用"}).click();
  assert.ok(await p.getByLabel("启动时隐藏主窗口").isChecked());
  await p.getByText("恢复默认").click();
  assert.equal(await p.getByLabel("启动时隐藏主窗口").isChecked(), false);
  await p.getByText("取消").click();
  assert.equal(await p.evaluate(() => window.calls.length), 1);
});

test("日志偏好即时更新且完整复制，关闭启动更新后可手动检查", async (t) => {
  const p = await windowFor(t, "preferences");
  const output = p.locator(".output");
  await output.getByText("ERROR 失败").waitFor();
  assert.equal(await output.innerText(), "ERROR 失败");
  assert.equal(await output.locator(".red").count(), 0);
  assert.deepEqual(await output.evaluate(el => [getComputedStyle(el).fontSize, getComputedStyle(el).whiteSpace]), ["18px","pre"]);
  await p.getByTitle("复制全部日志").click();
  assert.equal(await p.evaluate(() => window.calls[0][1].text), "INFO 开始\nWARN 等待\nERROR 失败");
  await p.evaluate(() => {
    window.saved = {level:"warn",highlight:true};
    window.dispatchEvent(new Event("preferences-changed"));
  });
  assert.equal(await output.locator(".orange").innerText(), "WARN 等待");
  assert.equal(await p.evaluate(() => window.checks), undefined);
  await p.locator("header").click({button:"right"});
  await p.getByRole("button", {name:"检查更新"}).click();
  await p.waitForFunction(() => window.checks === 1);
  await p.getByTitle("设置",{exact:true}).click();
  assert.equal(await p.evaluate(() => window.calls.at(-1)[0]), "open_settings");
});

test("快捷窗口仅列运行实例，保留搜索并定位日志，不误重启", async (t) => {
  const p = await windowFor(t, "quick-pref-residual");
  await p.locator(".matches button:enabled").waitFor();
  await p.locator("input").fill("Frame");
  await p.evaluate(() => window.dispatchEvent(new Event("quick-open")));
  await p.locator(".matches button:enabled").waitFor();
  assert.equal(await p.locator("input").inputValue(), "Frame");
  await p.locator("input").press("Enter");
  assert.deepEqual(await p.evaluate(() => window.calls), [["show_logs",{id:"Demo/Frame"}]]);
  assert.equal(await p.evaluate(() => window.dismissed), undefined);
});

test("快捷窗口按名称排序后回车仍操作对应模块", async (t) => {
  const p = await windowFor(t, "quick-sorted");
  await p.locator(".matches button:enabled").first().waitFor();
  await p.locator("input").press("Enter");
  assert.equal(await p.evaluate(() => window.calls[0][1].id), "Demo/Bidder");
});

test("设置窗口在最小尺寸无横向溢出，取消不写配置", async (t) => {
  const p = await windowFor(t, "settings-edit");
  await p.setViewportSize({ width: 650, height: 480 });
  for (const name of ["通用","快捷启动","外观与日志","通知"]) {
    await p.getByRole("button", {name,exact:true}).click();
    assert.ok(await p.evaluate(() => {
      const field = document.querySelector("fieldset");
      const footer = document.querySelector("footer");
      return field.scrollWidth <= field.clientWidth && footer.getBoundingClientRect().bottom <= innerHeight;
    }));
  }
  await p.getByLabel("启动失败").uncheck();
  await p.getByText("取消").click();
  assert.deepEqual(await p.evaluate(() => window.calls), []);
});

test("快捷键随配置更新，旧组合失效，设置入口可从键盘唤起", async (t) => {
  const p = await windowFor(t, "preferences");
  await p.getByTitle("设置", {exact:true}).waitFor();
  await p.evaluate(() => {
    window.saved = {shortcut:"Ctrl+Alt+K"};
    window.dispatchEvent(new Event("preferences-changed"));
  });
  await p.getByTitle("快捷启动", {exact:true}).filter({hasText:"K"}).waitFor();
  const mac = await p.evaluate(() => /mac/i.test(navigator.platform));
  await p.keyboard.press(mac ? "Alt+Space" : "Control+Alt+Space");
  assert.deepEqual(await p.evaluate(() => window.calls), []);
  await p.keyboard.press("Control+Alt+K");
  await p.keyboard.press(mac ? "Meta+Comma" : "Control+Comma");
  assert.deepEqual(await p.evaluate(() => window.calls.map(([cmd]) => cmd)), ["quick","open_settings"]);
});

test("设置中手动检查更新，保存其他偏好不覆盖主窗口的新主题", async (t) => {
  const p = await windowFor(t, "settings-edit");
  await p.getByText("在主窗口检查更新").click();
  assert.equal(await p.evaluate(() => window.calls[0][0]), "request_update_check");
  await p.evaluate(() => {
    localStorage.theme = "dark";
    window.dispatchEvent(new StorageEvent("storage", { key:"theme", newValue:"dark" }));
  });
  await p.getByRole("button",{name:"外观与日志"}).click();
  assert.equal(await p.getByLabel("主题").inputValue(), "dark");
  await p.getByLabel("自动换行").uncheck();
  await p.getByText("保存").click();
  assert.equal(await p.evaluate(() => localStorage.theme), "dark");
});

test("settings.json 损坏时设置窗口显示路径与错误，修复后可重试加载", async (t) => {
  const p = await windowFor(t, "settings-broken");
  await p.getByRole("alert").waitFor();
  assert.match(await p.getByRole("alert").innerText(), /\/demo\/settings\.json/);
  await p.evaluate(() => { window.repaired = true; });
  await p.getByRole("button", { name: "重试" }).click();
  await p.getByLabel("登录系统时自动启动").waitFor();
  assert.equal(await p.evaluate(() => window.dismissed), undefined);
});

test("录制快捷键时按 Esc 仅退出录制不关窗，带额外修饰键的逗号不误开设置", async (t) => {
  const p = await windowFor(t, "settings-edit");
  await p.getByLabel("启动时隐藏主窗口").check();
  await p.getByRole("button", { name: "快捷启动" }).click();
  const input = p.getByLabel("全局唤起快捷键");
  await input.focus();
  await input.press("Escape");
  assert.equal(await p.evaluate(() => window.dismissed), undefined);
  await p.getByRole("button", { name: "通用" }).click();
  assert.ok(await p.getByLabel("启动时隐藏主窗口").isChecked());

  const mainPage = await windowFor(t, "preferences");
  await mainPage.getByTitle("设置", { exact: true }).waitFor();
  const mac = await mainPage.evaluate(() => /mac/i.test(navigator.platform));
  await mainPage.keyboard.press(mac ? "Meta+Shift+Comma" : "Control+Shift+Comma");
  assert.deepEqual(await mainPage.evaluate(() => window.calls), []);
});

test("快捷窗口启动中执行打开网页会提示未就绪，关闭失焦隐藏时配置更新实时重排", async (t) => {
  const p = await windowFor(t, "quick-browser-starting");
  await p.locator(".matches button:enabled").first().waitFor();
  await p.locator("input").press("Enter");
  assert.equal(await p.locator("footer.red").innerText(), "服务尚未就绪，暂无法打开网页");
  assert.deepEqual(await p.evaluate(() => window.calls), []);
  assert.equal(await p.evaluate(() => window.dismissed), undefined);

  await p.evaluate(() => {
    Object.defineProperty(document, "hasFocus", { value: () => false, configurable: true });
    window.saved = { sort: "name", runningAction: "browser", hideBlur: false };
    window.dispatchEvent(new Event("preferences-changed"));
  });
  await p.waitForFunction(() =>
    document.querySelector(".matches button b")?.textContent?.includes("Bidder")
  );
});

test("主窗口弹窗打开时收到 show-logs 会关闭弹窗并直接定位目标日志", async (t) => {
  const p = await windowFor(t, "preferences");
  await p.getByRole("button", { name: "添加项目" }).click();
  await p.locator(".dialog, form").first().waitFor();
  await p.evaluate(() =>
    window.dispatchEvent(new CustomEvent("show-logs", { detail: "Demo/Bidder" }))
  );
  await p.locator(".console.large").waitFor();
  assert.equal(await p.locator(".console select").inputValue(), "Demo/Bidder");
  assert.equal(await p.locator(".backdrop").count(), 0);
});

test("运行中服务总览展示耗时、构建中样式、弹窗内报单条错误并支持全部停止", async (t) => {
  const p = await windowFor(t, "running-overview");
  await p.locator("article .timing").filter({ hasText: "启动 24s" }).waitFor();
  await p.locator("article i.orange").waitFor();
  await p.locator("article .timing").filter({ hasText: /\ds/ }).nth(1).waitFor();
  await p.getByRole("button", { name: "2 个活动进程" }).click();
  const dlg = p.locator('dialog[aria-label="运行中服务总览"]');
  await dlg.waitFor();
  await dlg.getByText("Demo · Frame").waitFor();
  await dlg.getByText("Demo · Bidder").waitFor();
  await dlg.locator(".meta i.orange").waitFor();
  await dlg.locator(".meta small").filter({ hasText: /\ds/ }).nth(1).waitFor();
  await dlg.getByTitle("重启").first().click();
  await dlg.getByText(/端口 9080 已被占用：java \(PID 12345\)/).waitFor();
  await dlg.getByRole("button", { name: "全部停止" }).click();
  await dlg.getByRole("button", { name: "确认停止全部 2 个服务？" }).waitFor();
  await dlg.getByRole("button", { name: "取消", exact: true }).click();
  await dlg.getByRole("button", { name: "全部停止", exact: true }).waitFor();
  assert.equal(
    (await p.evaluate(() => window.calls)).some(([cmd]) => cmd === "stop_all"),
    false,
  );
  await dlg.getByRole("button", { name: "全部停止" }).click();
  await dlg.getByRole("button", { name: "确认停止全部 2 个服务？" }).click();
  await dlg.getByText("已停止 2 个服务").waitFor();
  const calls = await p.evaluate(() => window.calls);
  assert.ok(calls.some(([cmd]) => cmd === "stop_all"));
  await dlg.getByText("当前没有运行中的服务").waitFor();

  const single = await windowFor(t, "running-single");
  await single.getByRole("button", { name: "1 个活动进程" }).click();
  const singleDlg = single.locator('dialog[aria-label="运行中服务总览"]');
  await singleDlg.getByRole("button", { name: "全部停止", exact: true }).click();
  await singleDlg.getByText("已停止 2 个服务").waitFor();
  assert.ok((await single.evaluate(() => window.calls)).some(([cmd]) => cmd === "stop_all"));
});

test("设置中心支持选择全局默认 JDK/Maven 并随配置保存", async (t) => {
  const p = await windowFor(t, "settings-default-tools");
  await p.locator("select#default-jdk").waitFor();
  await p.locator("select#default-jdk").selectOption("/custom");
  await p.locator("select#default-maven").selectOption("/m");
  await p.getByRole("button", { name: "保存" }).click();
  await p.waitForFunction(() => window.dismissed === true);
  const saved = (await p.evaluate(() => window.calls)).find(
    ([cmd]) => cmd === "save_preferences",
  )?.[1]?.value;
  assert.equal(saved.defaultJdk, "/custom");
  assert.equal(saved.defaultMaven, "/m");
});

test("项目工具与全局默认一致时，编辑弹窗下拉框正常回显不为空白", async (t) => {
  const p = await windowFor(t, "same-default-tool");
  await p.locator(".environment").waitFor();
  await p.locator(".environment").click();
  const dlg = p.locator("dialog[open]");
  await dlg.waitFor();
  assert.equal(await dlg.locator("select#jdk").inputValue(), "/jdk17");
  await dlg
    .locator("select#jdk option")
    .filter({ hasText: "与全局默认一致 — /jdk17" })
    .waitFor({ state: "attached" });
});

test("扫描管理切换页签时弹窗尺寸保持固定", async (t) => {
  const p = await windowFor(t, "diagnostics");
  await p.getByRole("button", { name: /扫描管理/ }).click();
  const dlg = p.locator('dialog[aria-label="扫描管理"]');
  await dlg.waitFor();
  const rect = () =>
    dlg.evaluate((el) => {
      const r = el.getBoundingClientRect();
      return { w: Math.round(r.width), h: Math.round(r.height) };
    });
  const first = await rect();
  await dlg.getByRole("button", { name: /已忽略/ }).click();
  assert.deepEqual(await rect(), first);
  await dlg.getByRole("button", { name: "扫描设置" }).click();
  assert.deepEqual(await rect(), first);
});

test("自动构建本地依赖开关与主窗口互补启动按钮联动", async (t) => {
  // 1. 设置页默认开启，可取消勾选并保存
  const settingsPage = await windowFor(t, "settings-default-tools");
  const toggle = settingsPage.getByLabel("启动前自动构建缺失或已修改的本地依赖");
  await toggle.waitFor();
  assert.ok(await toggle.isChecked());
  await toggle.uncheck();
  await settingsPage.getByRole("button", { name: "保存" }).click();
  await settingsPage.waitForFunction(() => window.dismissed === true);
  const saved = (await settingsPage.evaluate(() => window.calls)).find(
    ([cmd]) => cmd === "save_preferences",
  )?.[1]?.value;
  assert.equal(saved.autoBuildDeps, false);

  // 2. 开启自动构建时，主窗口卡片显示「跳过依赖直接启动」，点击传 buildDeps: false
  const autoPage = await windowFor(t, "preferences");
  await autoPage.getByTitle("跳过依赖直接启动").first().click();
  const autoCalls = await autoPage.evaluate(() => window.calls);
  assert.deepEqual(autoCalls.at(-1), [
    "action",
    { op: "start", id: "Demo/Frame", instance: undefined, buildDeps: false },
  ]);

  // 3. 关闭自动构建时，主窗口卡片显示「构建依赖并启动」，点击传 buildDeps: true
  const manualPage = await windowFor(t, "manual-build-deps");
  await manualPage.getByTitle("构建依赖并启动").first().click();
  const manualCalls = await manualPage.evaluate(() => window.calls);
  assert.deepEqual(manualCalls.at(-1), [
    "action",
    { op: "start", id: "Demo/Frame", instance: undefined, buildDeps: true },
  ]);

  // 4. 快捷窗口处于「构建中」状态执行打开网页应提示尚未就绪且不触发 action
  const quickBuilding = await windowFor(t, "quick-browser-building");
  await quickBuilding.locator(".matches button:enabled").first().waitFor();
  assert.ok((await quickBuilding.locator(".matches button").first().innerText()).includes("构建中"));
  await quickBuilding.locator("input").press("Enter");
  assert.equal(await quickBuilding.locator("footer.red").innerText(), "服务尚未就绪，暂无法打开网页");
  assert.deepEqual(await quickBuilding.evaluate(() => window.calls), []);
});

test("项目环境栏与编辑弹窗展示 IDEA userSettingsFile 并支持手动覆盖与恢复自动", async (t) => {
  const p = await windowFor(t, "idea-maven-settings");
  const env = p.locator(".environment");
  await env.waitFor();
  assert.ok((await env.innerText()).includes("settings_cqs.xml"));
  await env.click();
  const dlg = p.locator("dialog[open]");
  await dlg.waitFor();
  await dlg
    .locator("select#maven-settings option")
    .filter({ hasText: "自动（IDEA） — settings_cqs.xml" })
    .waitFor({ state: "attached" });
  await dlg.getByText("IDEA 自动识别：/work/maven/conf/settings_cqs.xml").waitFor();

  // 手动选择自定义 settings.xml 并保存
  await dlg.getByRole("button", { name: "选择文件…" }).click();
  assert.equal(
    await dlg.locator("select#maven-settings").inputValue(),
    "/custom/settings_override.xml",
  );
  await dlg.locator(".primary").click();
  await dlg.waitFor({ state: "detached" });
  const calls = await p.evaluate(() => window.calls);
  assert.deepEqual(calls.at(-1), [
    "set_tools",
    {
      key: "Demo",
      tools: {
        jdk: null,
        maven: null,
        maven_settings: "/custom/settings_override.xml",
      },
    },
  ]);

  // 再次打开选择文件后切到自动再切回自定义，无需重选即可保留原自定义项
  await env.click();
  await dlg.waitFor();
  await dlg.getByRole("button", { name: "选择文件…" }).click();
  await dlg.locator("select#maven-settings").selectOption({ index: 0 });
  assert.equal(
    await dlg.locator("select#maven-settings option").count(),
    2,
  );
  await dlg
    .locator("select#maven-settings")
    .selectOption("/custom/settings_override.xml");
  assert.equal(
    await dlg.locator("select#maven-settings").inputValue(),
    "/custom/settings_override.xml",
  );
  await dlg.locator("select#maven-settings").selectOption({ index: 0 });
  await dlg.locator(".primary").click();
  await dlg.waitFor({ state: "detached" });
  const calls2 = await p.evaluate(() => window.calls);
  assert.deepEqual(calls2.at(-1), [
    "set_tools",
    {
      key: "Demo",
      tools: { jdk: null, maven: null, maven_settings: null },
    },
  ]);

  // Windows 路径大小写不同但指向默认 Maven conf/settings.xml 时不在环境栏误显徽标
  const winPage = await windowFor(t, "win-default-maven-settings");
  const winEnv = winPage.locator(".environment");
  await winEnv.waitFor();
  assert.ok(!(await winEnv.innerText()).includes("settings.xml"));
});

test("同项目各应用分别显示 IDEA 配置，编辑项目时提示差异", async (t) => {
  const p = await windowFor(t, "module-settings");
  const env = p.locator(".environment");
  assert.match(await env.innerText(), /frame\.xml/);
  await p.locator("article").filter({ hasText: "Bidder" }).click();
  assert.match(await env.innerText(), /bidder\.xml/);
  await env.click();
  await p.locator("dialog .location").filter({ hasText: "各应用分别" }).waitFor();
});

test("正式扫描后同项目更新工具信息，默认应用不继承其他应用的配置", async (t) => {
  const p = await windowFor(t, "same-project-refresh");
  const env = p.locator(".environment");
  const bidder = p.locator("article").filter({ hasText: "Bidder" });
  await bidder.waitFor();
  assert.match(await env.innerText(), /frame\.xml/);
  await bidder.click();
  assert.doesNotMatch(await env.innerText(), /\.xml/);
  await env.click();
  await p.locator("dialog .location").filter({ hasText: "各应用分别" }).waitFor();
});

test("正式扫描后工具刷新失败不允许继续使用旧配置", async (t) => {
  const p = await windowFor(t, "refresh-failure");
  await p.locator(".environment").click();
  const dlg = p.locator("dialog[open]");
  await dlg.getByRole("button", { name: "选择文件…" }).click();
  await p.waitForFunction(() => !!window.finish);
  await p.evaluate(() => window.finish());
  await p.getByText(/刷新工具失败/).waitFor({ state: "attached" });
  assert.equal(await p.locator(".environment").count(), 0);
  await dlg.locator(".primary").click();
  await dlg.getByText(/启动环境信息不可用/).waitFor();
  assert.deepEqual(await p.evaluate(() => window.calls), []);
});

test("新实例首页失败清除旧日志并允许清屏恢复与从首页重试", async (t) => {
  const p = await windowFor(t, "epoch-error");
  await p.getByText("读取历史日志失败").waitFor();
  assert.equal(await p.locator(".output").getByText("上一实例日志").count(), 0);
  assert.ok(await p.getByTitle("复制全部日志").isDisabled());
  // 首页失败时尽管当前 0 行日志，工具栏清空日志与右键清屏必须保持可用以供恢复
  assert.equal(await p.getByTitle("清空日志").isDisabled(), false);
  await p.locator(".output").click({ button: "right" });
  assert.equal(await p.getByRole("button", { name: "清屏", exact: true }).isDisabled(), false);
  await p.keyboard.press("Escape");
  await p.getByTitle("清空日志").click();
  await p.waitForFunction(() => window.calls.some(([c, a]) => c === "action" && a.op === "clear"));
  await p.evaluate(() => { window.calls.length = 0; window.recover = true; });
  await p.locator(".output").getByText("新实例日志").waitFor();
  assert.equal(await p.evaluate(() => window.retry.since ?? 0), 0);
  await p.getByTitle("复制全部日志").click();
  assert.deepEqual(await p.evaluate(() => window.calls), [["copy_text", { text: "新实例日志" }]]);
});

async function openSelectionMenu(output) {
  const lastRow = output.locator("div").last();
  await lastRow.evaluate((el) => {
    const textNode = Array.from(el.childNodes).find(
      (n) => n.nodeType === Node.TEXT_NODE && n.nodeValue,
    );
    const range = document.createRange();
    range.setStart(textNode, 0);
    range.setEnd(textNode, 5);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
  });
  await lastRow.click({ button: "right" });
}

test("正常换代清除旧日志菜单，同周期追加保留选区", async (t) => {
  const p = await windowFor(t, "epoch-menu");
  const output = p.locator(".output");
  await output.getByText("上一实例日志").waitFor();
  await openSelectionMenu(output);
  const copy = p.getByRole("button", { name: "复制选中内容", exact: true });
  await copy.waitFor();
  await p.evaluate(() => { window.append = true; });
  await output.getByText("同周期追加").waitFor();
  assert.ok(await copy.isVisible());
  await p.evaluate(() => { window.nextEpoch = true; });
  await output.getByText("新实例首页").waitFor();
  assert.equal(await copy.count(), 0);
  await p.getByTitle("复制全部日志").click();
  assert.deepEqual(await p.evaluate(() => window.calls), [["copy_text", { text: "新实例首页" }]]);
});

for (const field of ["jdk", "maven_settings"]) {
  test(`编辑 ${field} 时刷新保留草稿并合并其他最新字段`, async (t) => {
    const p = await windowFor(t, "draft-refresh");
    await p.locator(".environment").click();
    const dlg = p.locator("dialog[open]");
    if (field === "jdk") await dlg.locator("#jdk").selectOption("/jdk11");
    else await dlg.getByRole("button", { name: "选择文件…" }).click();
    await p.waitForFunction(() => !!window.finish);
    await p.evaluate(() => window.finish());
    await p.locator(".environment").filter({ hasText: "3.9" }).waitFor({ state: "attached" });
    await dlg.locator(".primary").click();
    assert.deepEqual(await p.evaluate(() => window.calls.at(-1)[1].tools), {
      jdk: field === "jdk" ? "/jdk11" : "/jdk17",
      maven: "/mvn39",
      maven_settings: field === "jdk" ? "/new.xml" : "/custom/settings_override.xml",
    });
  });
}

test("诊断按原始行号定位跨页日志，折叠、脱敏复制和重试", async (t) => {
  const p = await windowFor(t, "diagnosis");
  await p.setViewportSize({ width: 960, height: 640 });
  const card = p.locator(".diagnosis");
  await card.waitFor();
  assert.equal(await card.locator(".explanation b").count(), 0);
  assert.ok((await p.locator(".output").boundingBox()).height > 30);
  assert.ok(await card.evaluate(el => el.scrollHeight <= el.clientHeight));
  await card.getByText("复制诊断").click();
  const copy = await p.evaluate(() => window.calls.at(-1)[1].text);
  assert.match(copy, /APP004/);
  assert.equal(await card.getByText("已复制诊断").count(), 1);
  assert.equal(await p.getByTitle("复制全部日志").count(), 1);
  assert.doesNotMatch(copy, /secret/);
  await card.locator(".diagnosis-title").click();
  const seq = await p.evaluate(() => window.seq);
  await p.waitForFunction(n => window.seq > n, seq);
  assert.equal(await card.locator(".diagnosis-title").getAttribute("aria-expanded"), "false");
  await card.getByText("定位日志").click();
  const row = p.locator(".diagnostic-line");
  await row.waitFor();
  assert.equal(await row.textContent(), "目标属性");
  await p.waitForFunction(() => {
    const target = document.querySelector(".diagnostic-line")?.getBoundingClientRect();
    const view = document.querySelector(".output").getBoundingClientRect();
    return target && target.top >= view.top && target.bottom <= view.bottom;
  });
  await p.locator('button[title="跟随最新日志"]').click();
  await p.getByText("没有符合筛选条件的日志").waitFor();
  await card.locator(".diagnosis-title").click();
  await card.getByText("重新启动").click();
  await card.waitFor({state: "detached"});
  assert.equal(await p.evaluate(() => window.calls.at(-1)[1].op), "start");
});

test("日志工具栏常驻诊断入口，可折叠报告、查看空状态并随模块重置", async (t) => {
  const p = await windowFor(t, "diagnosis");
  const button = p.locator(".tools").getByRole("button", { name: "诊断", exact: true });
  const details = p.locator(".diagnosis .explanation");
  await details.waitFor();
  await button.click();
  await details.waitFor({ state: "detached" });
  await button.click();
  await details.waitFor();
  await p.locator(".tools select").selectOption("Demo/Bidder");
  const hint = p.getByText(/暂无失败诊断/);
  await button.click();
  await hint.waitFor();
  await button.click();
  await hint.waitFor({ state: "detached" });
  await button.click();
  await p.locator(".tools select").selectOption("Demo/Frame");
  await details.waitFor();
  await hint.waitFor({ state: "detached" });
  await p.locator('button[title="清空日志"]').click();
  await p.locator('button[title="再次点击确认清空日志"]').click();
  await details.waitFor({ state: "detached" });
  await button.click();
  await hint.waitFor();
});

test("切换模块和清屏移除旧诊断", async (t) => {
  const p = await windowFor(t, "diagnosis");
  const card = p.locator(".diagnosis");
  await card.waitFor();
  await p.locator(".tools select").selectOption("Demo/Bidder");
  await card.waitFor({state: "detached"});
  await p.locator(".tools select").selectOption("Demo/Frame");
  await card.waitFor();
  await p.locator('button[title="清空日志"]').click();
  await p.locator('button[title="再次点击确认清空日志"]').click();
  await card.waitFor({state: "detached"});
});

test("清屏成功后快照失败会清除旧诊断、定位和复制入口", async (t) => {
  const p = await windowFor(t, "diagnosis");
  const card = p.locator(".diagnosis");
  await card.waitFor();
  await card.getByText("定位日志").click();
  await p.locator(".diagnostic-line").waitFor();
  await p.locator('[title^="搜索日志"]').click();
  await p.getByPlaceholder("搜索日志").fill("目标属性");
  await p.evaluate(() => window.failAfterClear = true);
  await p.locator('button[title="清空日志"]').click();
  await p.locator('button[title="再次点击确认清空日志"]').click();
  await p.getByText(/清屏后快照失败/).waitFor();
  assert.equal(await card.count(), 0);
  assert.equal(await p.locator(".diagnostic-line").count(), 0);
  assert.equal(await p.getByPlaceholder("搜索日志").count(), 0);
  assert.equal(await p.getByTitle("复制全部日志").isDisabled(), true);
  await p.getByTitle("暂停跟随").waitFor();
  await p.locator(".tools").getByRole("button", { name: "诊断", exact: true }).click();
  await p.getByText(/暂无失败诊断/).waitFor();
});

test("快捷窗只显示摘要并定位主窗口诊断", async (t) => {
  const p = await windowFor(t, "quick-diagnosis");
  await p.getByText("缺少配置属性").waitFor();
  await p.getByText("查看诊断").click();
  assert.deepEqual(await p.evaluate(() => window.calls), [["show_logs", {id:"Demo/Frame", diagnosis:true}]]);
});

test("暂停期间收到诊断不打断阅读，点击后补拉缺失页", async (t) => {
  const p = await windowFor(t, "paused-diagnosis");
  await p.getByText("普通输出").first().waitFor();
  await p.getByTitle("暂停跟随").click();
  await p.evaluate(() => window.failed = true);
  await p.getByText("定位日志").waitFor();
  assert.equal(await p.getByTitle("跟随最新日志").count(), 1);
  await p.getByText("定位日志").click();
  assert.equal(await p.locator(".diagnostic-line").textContent(), "目标属性");
});

test("诊断定位后外部换代恢复跟随，主动暂停不受影响", async t => {
  for (const locate of [true, false]) {
    const p = await windowFor(t, "diagnosis");
    await p.locator(".diagnosis").waitFor();
    if (locate) {
      await p.getByText("定位日志").click();
      await p.locator(".diagnostic-line").waitFor();
    } else await p.getByTitle("暂停跟随").click();
    await p.evaluate(() => window.externalStart = true);
    await p.locator(".diagnosis").waitFor({ state: "detached" });
    await p.getByTitle(locate ? "暂停跟随" : "跟随最新日志").waitFor();
    if (locate) await p.getByText("ERROR 新实例日志").waitFor();
    else assert.equal(await p.getByText("ERROR 新实例日志").count(), 0);
  }
});

for (const mode of ["暂停", "搜索"]) {
  test(mode + "期间外部重启清除旧日志，恢复时只读取新实例", async t => {
    const p = await windowFor(t, "epoch-menu");
    const output = p.locator(".output");
    await output.getByText("上一实例日志").waitFor();
    if (mode === "暂停") {
      await p.getByTitle("暂停跟随").click();
      await openSelectionMenu(output);
    } else {
      await p.locator('[title^="搜索日志"]').click();
      await p.getByPlaceholder("搜索日志").fill("上一实例");
      await output.locator("mark.current").waitFor();
    }
    await p.evaluate(() => window.nextEpoch = true);
    if (mode === "暂停") {
      await output.getByText("等待应用输出").waitFor();
      assert.equal(await p.getByText("复制选中内容").count(), 0);
      await p.getByTitle("跟随最新日志").click();
    }
    await output.getByText("新实例首页").waitFor();
    assert.equal(await p.getByPlaceholder("搜索日志").count(), 0);
    await p.getByTitle("复制全部日志").click();
    assert.deepEqual(await p.evaluate(() => window.calls.at(-1)), ["copy_text", {text:"新实例首页"}]);
  });
}

test("快捷窗口同名失败应用仍可按路径和端口区分", async t => {
  const p = await windowFor(t, "quick-twins");
  await p.setViewportSize({ width: 640, height: 425 });
  for (const [dir, port] of [["admin", 9080], ["public", 9081]]) {
    const row = p.locator(`.matches button[title$="Demo/${dir}/web"]`);
    await row.waitFor();
    const identity = row.locator(".identity");
    assert.ok((await identity.boundingBox()).height < 24);
    assert.ok(await identity.evaluate(el => el.scrollWidth <= el.clientWidth && el.querySelector(".parent").clientWidth > 45));
    const text = await row.innerText();
    assert.ok(text.includes(dir) && text.includes(String(port)) && text.includes("端口被占用"));
  }
});

test("查看日志保持折叠，查看诊断展开当前报告", async t => {
  const p = await windowFor(t, "diagnosis");
  await p.locator(".diagnosis-title").click();
  const show = detail => p.evaluate(detail =>
    window.dispatchEvent(new CustomEvent("show-logs", { detail })), detail);
  await show("Demo/Frame");
  assert.equal(await p.locator(".diagnosis-title").getAttribute("aria-expanded"), "false");
  await show({ id: "Demo/Frame", diagnosis: true });
  await p.locator(".diagnosis .explanation").waitFor();
});

test("诊断强制构建重启携带原实例和构建参数", async t => {
  const p = await windowFor(t, "rebuild-diagnosis");
  await p.getByText("构建依赖并重启").click();
  assert.deepEqual(await p.evaluate(() => window.calls.at(-1)),
    ["action", { op: "restart", id: "Demo/Frame", instance: 17, buildDeps: true }]);
});

test("跨页定位期间切换日志级别，补页完成后保留新筛选", async t => {
  const p = await windowFor(t, "paused-diagnosis");
  await p.getByText("普通输出").first().waitFor();
  await p.getByTitle("暂停跟随").click();
  await p.evaluate(() => { window.failed = true; window.holdPage = true; });
  await p.getByText("定位日志").click();
  await p.waitForFunction(() => !!window.releasePage);
  await p.evaluate(() => {
    window.saved = { level: "error" };
    window.dispatchEvent(new Event("preferences-changed"));
  });
  await p.getByText("没有符合筛选条件的日志").waitFor();
  const before = await p.evaluate(() => {
    window.holdPage = false;
    window.releasePage();
    return window.seq;
  });
  await p.waitForFunction(n => window.seq > n, before);
  assert.equal(await p.locator(".diagnostic-line").count(), 0);
  await p.getByText("没有符合筛选条件的日志").waitFor();
});

test("快捷键录错后再录有效组合会立即清除报错且忽略 AltGraph/IME/repeat 噪声", async (t) => {
  const p = await windowFor(t, "settings-edit");
  await p.getByRole("button", { name: "快捷启动" }).click();
  const input = p.getByLabel("全局唤起快捷键");
  await input.focus();
  await input.press("k");
  await p.getByRole("alert").filter({ hasText: /请按下 Ctrl/ }).waitFor();
  await input.press("Control+Alt+K");
  assert.equal(await p.getByRole("alert").count(), 0);
  await input.evaluate((el) => {
    for (const init of [
      { key: "AltGraph", code: "AltRight" },
      { key: "OS", code: "OSLeft" },
      { key: "Process", code: "" },
      { key: "k", code: "KeyK", repeat: true },
    ]) {
      el.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
    }
  });
  assert.equal(await p.getByRole("alert").count(), 0);
  await input.press("k");
  await p.getByRole("alert").waitFor();
  await input.blur();
  assert.equal(await p.getByRole("alert").count(), 0);
});

test("打开目录、IDEA、浏览器和停止其他模块不污染处理中状态也不切走当前日志", async (t) => {
  const p = await windowFor(t, "non-blocking-actions");
  await p.locator(".output").getByText("Frame 正在排查的日志").waitFor();
  const firstCard = p.locator("article").first();
  const secondCard = p.locator("article").nth(1);

  await secondCard.getByTitle(revealText).click();
  assert.equal(await p.locator(".tools select").inputValue(), "Demo/Frame");
  assert.equal(await secondCard.locator(".primary").innerText(), "停止");
  assert.equal(await secondCard.locator(".primary").isDisabled(), false);
  await p.evaluate(() => window.finishExternal());

  await p.getByRole("button", { name: "打开 IDEA" }).click();
  assert.equal(await firstCard.locator(".primary").innerText(), "停止");
  assert.equal(await firstCard.locator(".primary").isDisabled(), false);
  await p.evaluate(() => window.finishExternal());

  await secondCard.getByTitle("打开浏览器").click();
  await secondCard.locator(".primary").click();
  assert.equal(await p.locator(".tools select").inputValue(), "Demo/Frame");
  await p.locator(".output").getByText("Frame 正在排查的日志").waitFor();

  await p.evaluate(() => { window.failStop = true; });
  await secondCard.locator(".primary").click();
  await p.locator(".warn").filter({ hasText: "Bidder：Error: 停止进程组超时" }).waitFor();
  assert.equal(await p.locator(".tools select").inputValue(), "Demo/Frame");

  // 当前模块处于进程处理态时禁用工具栏清空和右键清屏
  await p.evaluate(() => { window.holdRestart = true; });
  await firstCard.getByTitle("重启", { exact: true }).click();
  assert.equal(await p.getByTitle("清空日志").isDisabled(), true);
  await p.locator(".output").click({ button: "right" });
  assert.equal(await p.getByRole("button", { name: "清屏", exact: true }).isDisabled(), true);
  await p.keyboard.press("Escape");
  await p.evaluate(() => window.finishRestart());

  assert.deepEqual(
    await p.evaluate(() => window.calls.map(([, a]) => [a.op, a.id])),
    [
      ["folder", "Demo/Bidder"],
      ["idea", "Demo/Frame"],
      ["browser", "Demo/Bidder"],
      ["stop", "Demo/Bidder"],
      ["stop", "Demo/Bidder"],
      ["restart", "Demo/Frame"],
    ],
  );
});

test("运行中未识别 URL 时多窗口统一禁用或拦截打开网页，动态端口统一显示端口待定", async (t) => {
  const p = await windowFor(t, "browser-url-and-port");
  const card = p.locator("article").first();
  await card.locator("code").filter({ hasText: "端口待定" }).waitFor();
  assert.equal(
    await p.locator(".tools select option").first().textContent(),
    "Frame · 端口待定",
  );
  assert.equal(await card.getByTitle("打开浏览器").isDisabled(), true);

  await p.evaluate(() => { window.hasUrl = true; });
  await p.waitForFunction(() => !document.querySelector('article button[title="打开浏览器"]')?.disabled);

  const q = await windowFor(t, "quick-browser-no-url");
  await q.locator(".matches small").filter({ hasText: "端口待定" }).waitFor();
  await q.locator("input").press("Enter");
  assert.equal(await q.locator("footer.red").innerText(), "服务尚未就绪，暂无法打开网页");
  assert.deepEqual(await q.evaluate(() => window.calls), []);
});

test("空态按钮禁用、移除购物袋图标，日志筛选空态支持临时显示全部并收回", async (t) => {
  const p = await windowFor(t, "empty-and-filter-override");
  await p.setViewportSize({ width: 900, height: 650 });
  await p.locator(".output").getByText("等待应用输出").waitFor();
  assert.equal(await p.locator("svg.lucide-shopping-bag").count(), 0);
  assert.equal(await p.getByRole("button", { name: "0 个活动进程" }).isDisabled(), true);
  assert.equal(await p.locator('[title^="搜索日志"]').isDisabled(), true);
  assert.equal(await p.getByTitle("暂停跟随").isDisabled(), true);
  assert.equal(await p.getByTitle("复制全部日志").isDisabled(), true);
  assert.equal(await p.getByTitle("清空日志").isDisabled(), true);
  await p.keyboard.press(process.platform === "darwin" ? "Meta+f" : "Control+f");
  assert.equal(await p.getByPlaceholder("搜索日志").count(), 0);

  await p.locator("article").nth(1).click();
  await p.locator(".output").getByText(/当前仅显示错误日志.*已隐藏 2 行/).waitFor();
  await p.getByRole("button", { name: "临时显示全部" }).click();
  await p.locator(".output").getByText("INFO 普通信息 1").waitFor();
  await p.getByTitle("清空日志").click();
  await p.getByTitle("再次点击确认清空日志").waitFor();
  // 最小验收尺寸 900×650 下，筛选胶囊与展开的二次确认按钮不得横向溢出
  assert.equal(
    await p.locator(".tools").evaluate((el) => el.scrollWidth <= el.clientWidth),
    true,
  );
  // 点击主界面其他区域自动复位二次确认
  await p.locator(".output").click();
  await p.getByTitle("清空日志").waitFor();
  await p.getByRole("button", { name: "已显示全部" }).click();
  await p.locator(".output").getByText(/没有符合筛选条件的日志/).waitFor();
});

test("损坏的 localStorage 不导致主窗口或快捷窗口崩溃", async (t) => {
  const p = await windowFor(t, "corrupt-storage");
  await p.getByRole("heading", { name: "Demo" }).waitFor();
  const q = await windowFor(t, "quick-corrupt-storage");
  await q.locator(".matches button").first().waitFor();
});

test("中文输入法组合态不误触侧栏切换、快捷启动和日志搜索，弹窗关闭还原焦点", async (t) => {
  // 1. 侧栏搜索 & 行内重命名 IME 防误触 + 焦点还原
  const p = await windowFor(t, "groups");
  const search = p.getByPlaceholder("搜索项目或应用");
  await search.fill("Other");
  await search.evaluate((el) => {
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true }));
  });
  assert.equal(await p.locator("h1").innerText(), "Demo");

  // 2. ProjectDialog / ScanManager / 行内重命名关闭还原焦点
  const addBtn = p.getByRole("button", { name: "添加项目" });
  await addBtn.focus();
  await addBtn.click();
  await p.locator("dialog[open]").waitFor();
  await p.getByRole("button", { name: "取消" }).click();
  await p.waitForFunction(() => document.activeElement?.textContent?.includes("添加项目"));

  const scanBtn = p.locator("button.manage");
  await scanBtn.focus();
  await scanBtn.click();
  await p.locator("dialog[open]").waitFor();
  await p.locator("dialog[open] button[title='关闭']").click();
  await p.waitForFunction(() => document.activeElement?.classList.contains("manage"));

  const renameBtn = p.getByTitle("设置项目别名");
  await renameBtn.focus();
  await renameBtn.click();
  const renameInput = p.getByPlaceholder("留空恢复目录名");
  await renameInput.waitFor();
  await p.waitForFunction(() => document.activeElement?.getAttribute("placeholder") === "留空恢复目录名");
  await renameInput.press("Escape");
  await p.waitForFunction(() => document.activeElement?.getAttribute("title") === "设置项目别名");

  // 3. show-logs 关闭已打开的 RunningDialog 和 ScanManager
  const r = await windowFor(t, "running-overview");
  await r.locator(".running-btn").click();
  await r.locator("dialog[open]").waitFor();
  await r.evaluate(() => window.dispatchEvent(new CustomEvent("show-logs", { detail: "Demo/Frame" })));
  assert.equal(await r.locator("dialog[open]").count(), 0);
  await r.locator("button.manage").click();
  await r.locator("dialog[open]").waitFor();
  await r.evaluate(() => window.dispatchEvent(new CustomEvent("show-logs", { detail: "Demo/Frame" })));
  assert.equal(await r.locator("dialog[open]").count(), 0);

  // 3b. 日志搜索 IME 组合态防误触 + 点击关闭按钮与 Esc 还原焦点到搜索按钮
  const findBtn = r.locator('[title^="搜索日志"]');
  await findBtn.click();
  const findInput = r.getByPlaceholder("搜索日志");
  await findInput.fill("运行日志");
  await findInput.evaluate((el) => {
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true, cancelable: true }));
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", isComposing: true, bubbles: true, cancelable: true }));
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", isComposing: true, bubbles: true, cancelable: true }));
  });
  assert.equal(await findInput.count(), 1);
  await r.getByTitle("关闭搜索").click();
  await r.waitForFunction(() => document.activeElement?.getAttribute("title")?.startsWith("搜索日志"));

  // 4. 快捷窗口 IME 组合态下 Enter / ArrowDown / Escape 均不误触发
  const q = await windowFor(t, "quick-normal");
  const qInput = q.locator("input");
  await q.locator(".matches button").first().waitFor();
  await qInput.evaluate((el) => {
    for (const key of ["Enter", "ArrowDown", "Escape"]) {
      el.dispatchEvent(new KeyboardEvent("keydown", { key, isComposing: true, bubbles: true, cancelable: true }));
    }
  });
  assert.deepEqual(await q.evaluate(() => window.calls), []);
  assert.equal(await q.locator(".matches button.hit").innerText().then((s) => s.includes("Frame")), true);

  // 5. 设置窗口复选框聚焦时按 Esc 可正常关闭
  const s = await windowFor(t, "settings-load");
  const cb = s.locator('input[type="checkbox"]').first();
  await cb.focus();
  await s.keyboard.press("Escape");
  await s.waitForFunction(() => window.dismissed === true || window.calls?.some(([c]) => c === "dismiss"));
});

test("Windows 大小写路径下拉不空白、回退输入框保留空格且右键编辑还原侧栏焦点", async (t) => {
  // 1. Settings <select> 大小写/尾斜杠等价匹配时仍选中有效项，不出现空白下拉
  const sc = await windowFor(t, "settings-case-select");
  const jdkSelect = sc.locator("#default-jdk");
  await jdkSelect.waitFor();
  assert.equal(await jdkSelect.inputValue(), "C:\\Java\\jdk-17");

  // 2. Settings 回退 <input> 允许正常输入中间空格，仅在保存时 trim
  const sf = await windowFor(t, "settings-fallback-spaces");
  const jdkInput = sf.locator("#default-jdk");
  await jdkInput.waitFor();
  await jdkInput.fill("C:\\Program Files\\Java\\jdk-21 ");
  assert.equal(await jdkInput.inputValue(), "C:\\Program Files\\Java\\jdk-21 ");
  await sf.getByRole("button", { name: "保存" }).click();
  await sf.waitForFunction(() => window.dismissed === true);
  assert.equal(
    await sf.evaluate(() => window.calls.find(([c]) => c === "save_preferences")?.[1]?.value?.defaultJdk),
    "C:\\Program Files\\Java\\jdk-21",
  );

  // 3. ProjectDialog 大小写路径下拉选中正常，右键菜单编辑关闭后焦点回到侧栏项目按钮
  const pc = await windowFor(t, "project-case-select");
  const sidebarProj = pc.locator("nav button[title='Demo']");
  await sidebarProj.click({ button: "right" });
  await pc.locator(".project-menu button", { hasText: "编辑项目" }).click();
  const dlg = pc.locator("dialog[open]");
  await dlg.waitFor();
  assert.equal(await dlg.locator("#jdk").inputValue(), "C:\\Java\\jdk-21");
  await dlg.getByRole("button", { name: "取消" }).click();
  await pc.waitForFunction(() => document.activeElement?.getAttribute("title") === "Demo");
});

test("RunningDialog 单项停服进行中禁用全部停止与关闭，淘汰日志基址下诊断精准定位，Windows 更新成功不锁死", async (t) => {
  // 1. RunningDialog 单项 stop 在途时，全部停止、关闭与日志跳转必须同时禁用防并发
  const rp = await windowFor(t, "running-pending-stop");
  await rp.locator(".running-btn").click();
  const dlg = rp.locator("dialog[open]");
  await dlg.waitFor();
  await dlg.locator(".stop-btn").first().click();
  assert.equal(await dlg.getByRole("button", { name: "全部停止" }).isDisabled(), true);
  assert.equal(await dlg.locator("button[title='关闭']").isDisabled(), true);
  assert.equal(await dlg.locator("button[title='定位并查看日志']").first().isDisabled(), true);
  await rp.evaluate(() => window.finishStop());
  await rp.waitForFunction(() => !document.querySelector("dialog[open] button[title='关闭']")?.disabled);

  // 2. 内存回退淘汰产生非零 log_start 时，诊断定位按绝对行号减 log_start 精准高亮目标行
  const ev = await windowFor(t, "diagnosis-evicted-base");
  await ev.getByRole("button", { name: "定位日志" }).click();
  const highlighted = ev.locator(".diagnostic-line");
  await highlighted.waitFor();
  assert.equal(await highlighted.innerText(), "ERROR 目标诊断行");

  // 3. 非 macOS 平台更新安装返回成功后复位 busy 并提示按安装程序完成更新
  if (process.platform !== "darwin") {
    const up = await windowFor(t, "update-ok");
    const installBtn = up.getByRole("button", { name: "下载、安装并重启" });
    await installBtn.waitFor();
    await installBtn.click();
    await up.locator(".update").filter({ hasText: "已启动安装程序，请按提示完成更新" }).waitFor();
    assert.equal(await up.getByTitle("关闭更新提示").isDisabled(), false);
  }
});
