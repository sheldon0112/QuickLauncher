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
    const warnings = s.startsWith("diagnostics") ? [{
      key: { path: "/demo/旧目录：web", kind: "缺少 POM" },
      detail: "检查目录", ignored: false,
    }] : [];
    if (s === "diagnostics-bulk")
      warnings.push({ key: { path: "/demo/next", kind: "目录读取失败" }, detail: "请重试", ignored: false });
    const cleared = new Set();
    window.calls = [];
    window.__TAURI_INTERNALS__ = {
      invoke: async (cmd, a) => {
        if (cmd === "check_update") {
          window.checks = (window.checks || 0) + 1;
          if (s === "latest" && window.checks === 1) await new Promise((r) => (window.finish = r));
          if (s === "offline") throw "网络不可用";
          return ["0.2.0", s === "update" ? "0.3.0" : null];
        }
        if (cmd === "install_update") {
          window.calls.push([cmd, a]);
          throw "请先停止所有服务";
        }
        if (cmd === "scan") {
          const result = { settings: structuredClone(settings), default_root: "/default", warnings: structuredClone(warnings) };
          const cached = ["First", "Second"].map((name) => ({
            id: "Cached/" + name, project: "Cached", port: null,
          }));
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
          if (++opens === 2) await new Promise((r) => (window.finish = r));
          return opens === 1 ? items : items.slice(1);
        }
        if (cmd === "snapshot") {
          const n = ++seq;
          window.seq = n;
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
          return {
            configured: { Demo: { jdk: "/custom", maven: null } },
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
        if (cmd === "action" && a.op === "clear") cleared.add(a.id);
        if (cmd === "action" && s === "quick-retry") throw new Error("启动失败");
        if (cmd === "action" && s === "rescan")
          return new Promise((_, reject) => {
            window.fail = () => reject("端口冲突");
          });
        if (cmd === "action" || cmd === "set_tools")
          window.calls.push([cmd, a]);
      },
    };
  }, scenario);
  await page.goto("http://localhost/" + (scenario.startsWith("quick") ? "?quick" : ""));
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
  await p.getByRole("button", { name: "复制选中内容", exact: true }).click();
  assert.deepEqual(await p.evaluate(() => window.calls.at(-1)), [
    "copy_text",
    { text: "历史日志行" },
  ]);

  // 清屏后日志为空，工具栏复制按钮禁用
  await p.getByTitle("清空日志").click();
  await output.getByText("等待应用输出").waitFor();
  assert.equal(await p.getByTitle("复制全部日志").isDisabled(), true);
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
