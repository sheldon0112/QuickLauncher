import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { addWindows, changes, launcher, nextVersion, verifyDraft } from "../scripts/release.mjs";

test("只接受递增的三段正式版本", () => {
  assert.equal(nextVersion("v0.10.0", "0.9.9"), "0.10.0");
  assert.equal(nextVersion("1.0.0", "0.9.9"), "1.0.0");
  for (const input of ["0.2.0", "0.1.9", "0.3", "01.0.0", "v1.2.3-beta", "1.2.3/..", "--help"])
    assert.throws(() => nextVersion(input, "0.2.0"));
});

test("桌面版本、锁文件和下载链接同步，保留历史版本说明", () => {
  const files = ["src-tauri/tauri.conf.json", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock", "README.md"]
    .map(path => readFileSync(path, "utf8"));
  const current = JSON.parse(files[0]).version;
  const [config, cargo, lock, readme] = changes(files, current, "9.8.7");
  assert.equal(JSON.parse(config).version, "9.8.7");
  assert.match(cargo, /^version\s*=\s*"9\.8\.7"/m);
  assert.match(lock, /name = "quicklauncher-desktop"\r?\nversion = "9\.8\.7"/);
  for (const eol of ["\n", "\r\n"]) {
    const sample = [...files];
    sample[2] = files[2].replace(/\r?\n/g, eol);
    const [, , updatedLock] = changes(sample, current, "9.8.7");
    assert.ok(updatedLock.includes(`name = "quicklauncher-desktop"${eol}version = "9.8.7"`));
  }
  assert.ok(readme.includes("download/v9.8.7/QuickLauncher_9.8.7_aarch64.dmg.sha256"));
  assert.ok(readme.includes("shasum -a 256 -c QuickLauncher_9.8.7_aarch64.dmg.sha256"));
  assert.ok(readme.includes("从桌面版 v0.2.0 起"));
  assert.ok(readme.includes("v0.1.0 用户"));
  files[2] = "";
  assert.throws(() => changes(files, current, "9.8.7"), /版本不一致/);
});

test("公开前拒绝错误提交、缺失或内容不符的附件", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "ql-assets-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, "latest.json");
  writeFileSync(path, "abc");
  const asset = { name: "latest.json", size: 3, state: "uploaded",
    digest: "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" };
  const release = { draft: true, target_commitish: "head", assets: [asset] };
  verifyDraft(release, "head", [path]);
  assert.throws(() => verifyDraft(release, "other", [path]));
  assert.throws(() => verifyDraft({ ...release, assets: [] }, "head", [path]));
  assert.throws(() => verifyDraft({ ...release, draft: false }, "head", [path]));
  writeFileSync(path, "xyz");
  assert.throws(() => verifyDraft(release, "head", [path]), /校验失败/);
});

test("只允许退出用户应用目录中的单个空闲实例", () => {
  const path = join(homedir(), "Applications/QuickLauncher.app/Contents/MacOS/quicklauncher-desktop");
  const idle = "101 1 " + path;
  assert.equal(launcher("201 1 /usr/bin/java"), undefined);
  assert.equal(launcher("201 1 quicklauncher-desktop"), undefined);
  assert.equal(launcher(idle), "101");
  assert.throws(() => launcher(idle + "\n202 101 /usr/bin/java"), /停止/);
  assert.throws(() => launcher("101 1 /tmp/quicklauncher-desktop"), /退出/);
  assert.throws(() => launcher(idle + "\n102 1 " + path), /退出/);
});

test("Windows 安装包校验通过后合并双端清单，保留 macOS 签名", t => {
  const dir = mkdtempSync(join(tmpdir(), "ql-win-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, "latest.json");
  const exe = "QuickLauncher_9.8.7_x64-setup.exe";
  const installer = join(dir, exe);
  writeFileSync(path, JSON.stringify({ version: "9.8.7", platforms: { "darwin-aarch64": { signature: "mac" } } }));
  writeFileSync(installer, "abc");
  writeFileSync(installer + ".sig", "win\n");
  writeFileSync(installer + ".sha256", "bad");
  assert.throws(() => addWindows("9.8.7", dir), /校验失败/);
  writeFileSync(installer + ".sha256", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  " + exe + "\r\n");
  assert.equal(addWindows("9.8.7", dir).length, 3);
  const { platforms } = JSON.parse(readFileSync(path));
  assert.equal(platforms["darwin-aarch64"].signature, "mac");
  assert.equal(platforms["windows-x86_64"].signature, "win");
  assert.ok(platforms["windows-x86_64"].url.endsWith("/v9.8.7/" + exe));
});
