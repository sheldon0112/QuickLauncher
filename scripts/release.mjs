import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync,
  rmSync, statSync, symlinkSync, writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repo = "sheldon0112/QuickLauncher";
const app = "QuickLauncher.app";
const bundle = "src-tauri/target/release/bundle/macos";
const files = ["src-tauri/tauri.conf.json", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock", "README.md"];
const read = path => readFileSync(path, "utf8");
const run = (cmd, ...args) => execFileSync(cmd, args, { stdio: "inherit" });
const output = (cmd, ...args) => execFileSync(cmd, args, { encoding: "utf8" }).trim();
const hash = path => createHash("sha256").update(readFileSync(path)).digest("hex");
function ensure(ok, message) {
  if (!ok) throw new Error(message);
}

export function nextVersion(input, current) {
  const match = /^v?((?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*))$/.exec(input);
  ensure(match, "请指定正式版本号，例如 npm run release -- 0.2.1");
  const parts = match[1].split(".").map(Number);
  const old = current.split(".").map(Number);
  const index = parts.findIndex((n, i) => n !== old[i]);
  ensure(parts.every(Number.isSafeInteger) && parts[index] > old[index], "版本必须高于 " + current);
  return match[1];
}

export function changes(original, current, version) {
  const patterns = [
    /("version"\s*:\s*")([^"]+)/,
    /(^version\s*=\s*")([^"]+)/m,
    /(name = "quicklauncher-desktop"\r?\nversion = ")([^"]+)/,
  ];
  const updated = patterns.map((pattern, i) => {
    ensure(original[i].match(pattern)?.[2] === current, files[i] + " 版本不一致");
    return original[i].replace(pattern, (_, prefix) => prefix + version);
  });
  const readme = original[3].replace(/^.*(?:releases\/download\/|shasum -a 256 -c QuickLauncher_|使用临时签名|手动下载安装上方).*$/gm,
    line => line.replaceAll(current, version));
  const url = `https://github.com/${repo}/releases/download/v${version}/QuickLauncher_${version}_aarch64.dmg`;
  ensure(readme.includes(url + ")") && readme.includes(url + ".sha256)"), "README 下载地址不匹配");
  return [...updated, readme];
}

function verifyApp(path, version) {
  run("codesign", "--verify", "--deep", "--strict", path);
  ensure(output("plutil", "-extract", "CFBundleShortVersionString", "raw", path + "/Contents/Info.plist") === version, "应用版本不符");
}

function build(version, dir, work) {
  run("npm", "run", "test:ui");
  for (const manifest of ["Cargo.toml", "src-tauri/Cargo.toml"]) {
    const args = ["--manifest-path", manifest];
    run("cargo", "fmt", ...args, "--check");
    run("cargo", "clippy", ...args, "--locked", "--all-targets", "--", "-D", "warnings");
    run("cargo", "test", ...args, "--locked");
  }
  run("npm", "run", "app:update");
  run("cargo", "test", "--locked", "--manifest-path", "src-tauri/Cargo.toml", "--", "--ignored");
  const source = join(bundle, app);
  verifyApp(source, version);
  const dmg = `QuickLauncher_${version}_aarch64.dmg`;
  const archive = app + ".tar.gz";
  const names = [archive, archive + ".sig", "latest.json"];
  for (const name of names) copyFileSync(join(bundle, name), join(dir, name));
  const root = join(work, "root");
  const mount = join(work, "mount");
  mkdirSync(root);
  mkdirSync(mount);
  run("ditto", "--noextattr", source, join(root, app));
  symlinkSync("/Applications", join(root, "Applications"));
  const image = join(dir, dmg);
  run("hdiutil", "create", "-ov", "-quiet", "-volname", "QuickLauncher", "-srcfolder", root, "-fs", "HFS+", "-format", "UDZO", image);
  run("hdiutil", "verify", "-quiet", image);
  run("hdiutil", "attach", "-quiet", "-readonly", "-nobrowse", "-mountpoint", mount, image);
  try {
    verifyApp(join(mount, app), version);
    run("diff", "-qr", source, join(mount, app));
    ensure(output("readlink", join(mount, "Applications")) === "/Applications", "安装快捷方式异常");
  } finally {
    run("hdiutil", "detach", "-quiet", mount);
  }
  writeFileSync(image + ".sha256", hash(image) + "  " + dmg + "\n");
  return [...names, dmg, dmg + ".sha256"].map(name => join(dir, name));
}

function main(args) {
  const dry = args.includes("--dry-run") || process.env.npm_config_dry_run === "true";
  const versions = args.filter(arg => arg !== "--dry-run");
  ensure(versions.length === 1, "用法：npm run release -- 版本号 [--dry-run]");
  const root = process.cwd();
  const original = files.map(read);
  const current = JSON.parse(original[0]).version;
  const version = nextVersion(versions[0], current);
  const next = changes(original, current, version);
  ensure(process.platform === "darwin" && process.arch === "arm64", "仅支持 Apple 芯片 Mac");
  const key = join(homedir(), ".tauri/quicklauncher.key");
  ensure((statSync(key).mode & 0o077) === 0, "签名私钥权限过宽");
  ensure(read(key + ".pub").trim() === JSON.parse(original[0]).plugins.updater.pubkey, "签名公钥不匹配");
  const tag = "v" + version;
  run("node", "--test", "tests/release.mjs");
  const work = mkdtempSync(join(tmpdir(), "quicklauncher-"));
  const dir = join(root, "src-tauri/target", dry ? "rehearsals" : "releases", tag);
  try {
    if (dry) {
      const copy = join(work, "source");
      const paths = output("git", "ls-files", "-z").split("\0").filter(Boolean);
      for (const file of paths) {
        mkdirSync(dirname(join(copy, file)), { recursive: true });
        copyFileSync(file, join(copy, file));
      }
      symlinkSync(join(root, "node_modules"), join(copy, "node_modules"));
      process.chdir(copy);
    } else {
      preflight(tag);
    }
    mkdirSync(dir, { recursive: true });
    const head = dry ? null : output("git", "rev-parse", "HEAD");
    let committed = false;
    try {
      files.forEach((file, i) => writeFileSync(file, next[i]));
      const assets = build(version, dir, work);
      console.log("已验证发布文件", dir);
      if (dry) return;
      ensure(files.every((file, i) => read(file) === next[i]), "发布期间版本文件发生变化");
      const other = output("git", "status", "--porcelain", "--", ".", ...files.map(file => ":(exclude)" + file));
      ensure(!other && output("git", "rev-parse", "HEAD") === head && output("git", "branch", "--show-current") === "main", "构建期间工作区或分支发生变化");
      run("git", "diff", "--check");
      run("git", "commit", "--only", "-m", "chore: 发布 QuickLauncher " + tag, "--", ...files);
      committed = true;
      publish(tag, assets, work);
      install(version, join(work, "root", app));
    } finally {
      if (!dry && !committed) files.forEach((file, i) => {
        if (read(file) === next[i]) writeFileSync(file, original[i]);
      });
    }
  } finally {
    process.chdir(root);
    rmSync(work, { recursive: true, force: true });
  }
}

function preflight(tag) {
  ensure(output("git", "branch", "--show-current") === "main" && !output("git", "status", "--porcelain"), "请先审核并提交修改，保持 main 工作区干净");
  const origin = output("git", "remote", "get-url", "--push", "--all", "origin").replace(/\.git$/, "");
  ensure(["https://github.com/" + repo, "git@github.com:" + repo].includes(origin), "origin 推送地址与发布仓库不符");
  const refs = output("git", "ls-remote", origin + ".git", "refs/heads/main", "refs/tags/" + tag);
  ensure(refs.endsWith("refs/heads/main") && !refs.includes("\n"), "远程标签已存在或缺少 main");
  run("git", "merge-base", "--is-ancestor", refs.split("\t")[0], "HEAD");
  ensure(!output("git", "tag", "--list", tag), "本地标签已存在");
  ensure(output("gh", "api", "repos/" + repo, "--jq", ".permissions.push") === "true", "请检查 gh 账号和仓库权限");
  ensure(!output("gh", "release", "list", "-R", repo, "-L", "100", "--json", "tagName", "--jq", ".[].tagName").split("\n").includes(tag), "已存在同名发布或草稿");
  nextVersion(tag, output("gh", "release", "view", "-R", repo, "--json", "tagName", "--jq", ".tagName").replace(/^v/, ""));
  launcher();
}

export function verifyDraft(release, sha, assets) {
  ensure(release.draft && release.target_commitish === sha && release.assets.length === assets.length, "草稿提交或附件数量异常");
  for (const path of assets) {
    const asset = release.assets.find(item => item.name === basename(path));
    ensure(asset?.state === "uploaded" && asset.size === statSync(path).size && asset.digest === "sha256:" + hash(path), "附件校验失败：" + path);
  }
}

export function addWindows(version, dir) {
  const exe = "QuickLauncher_" + version + "_x64-setup.exe";
  const installer = join(dir, exe);
  const checksum = installer + ".sha256";
  const sig = installer + ".sig";
  ensure(read(checksum).trim() === hash(installer) + "  " + exe, "Windows 安装包校验失败");
  const signature = read(sig).trim();
  ensure(signature, "Windows 更新签名为空");
  const path = join(dir, "latest.json");
  const manifest = JSON.parse(read(path));
  ensure(manifest.version === version && manifest.platforms?.["darwin-aarch64"], "更新清单版本或平台不符");
  manifest.platforms["windows-x86_64"] = {
    url: "https://github.com/" + repo + "/releases/download/v" + version + "/" + exe,
    signature,
  };
  writeFileSync(path, JSON.stringify(manifest, null, 2) + "\n");
  return [installer, checksum, sig];
}

function windowsBuild(tag, sha, dir) {
  const url = output("gh", "workflow", "run", "release.yml", "-R", repo, "--ref", "main",
    "-f", "version=" + tag.slice(1), "-f", "windows_only=true");
  const id = url.match(/\/actions\/runs\/(\d+)/)?.[1];
  ensure(id, "未获取到 Windows 构建编号，请检查 GitHub Actions");
  console.log("正在构建 Windows 安装包", url);
  run("gh", "run", "watch", id, "-R", repo, "--compact", "--interval", "30", "--exit-status");
  const result = JSON.parse(output("gh", "run", "view", id, "-R", repo, "--json", "headSha,conclusion"));
  ensure(result.headSha === sha && result.conclusion === "success", "Windows 构建提交或结果不符");
  run("gh", "run", "download", id, "-R", repo, "-n", "windows-release", "-D", dir);
  return addWindows(tag.slice(1), dir);
}

function publish(tag, assets, work) {
  const sha = output("git", "rev-parse", "HEAD");
  run("git", "push", "origin", sha + ":refs/heads/main");
  assets.push(...windowsBuild(tag, sha, dirname(assets[0])));
  const notes = "Apple 芯片 Mac 请下载 DMG，Windows x64 请下载 EXE 安装包，并核对同名 SHA-256 校验文件。升级前先停止服务并退出旧版。\n\n" +
    "macOS 应用使用临时签名，未经 Apple 公证。请参阅 [安装与更新说明](https://github.com/" + repo + "/blob/" + tag + "/README.md)。";
  run("gh", "release", "create", tag, ...assets, "-R", repo, "--draft", "--target", sha,
    "--title", "QuickLauncher " + tag, "--notes", notes, "--generate-notes");
  const api = "repos/" + repo + "/releases";
  const draft = JSON.parse(output("gh", "api", api, "--jq", '.[] | select(.tag_name=="' + tag + '")'));
  verifyDraft(draft, sha, assets);
  run("gh", "release", "edit", tag, "-R", repo, "--draft=false", "--latest");
  ensure(output("git", "ls-remote", "origin", "refs/tags/" + tag).startsWith(sha + "\t"), "远程标签提交不符");
  for (const path of assets) {
    const name = basename(path);
    const download = join(work, name);
    run("curl", "-fsSL", "--proto", "=https", "--retry", "2", "--max-time", "120", "-o", download,
      "https://github.com/" + repo + "/releases/download/" + tag + "/" + name);
    ensure(hash(download) === hash(path), "公开下载校验失败：" + name);
  }
  for (let i = 0; i < 13; i++) {
    if (output("gh", "api", api + "/latest", "--jq", ".tag_name") === tag) return;
    run("sleep", "5");
  }
  throw new Error("已发布，GitHub 最新版本接口尚未同步");
}

const applications = join(homedir(), "Applications");
const destination = join(applications, app);
const binary = join(destination, "Contents", "MacOS", "quicklauncher-desktop");
export function launcher(list = output("ps", "-axo", "pid=,ppid=,comm=")) {
  const processes = list.split(/\r?\n/).map(line => line.trim().split(/\s+/));
  const instances = processes.filter(parts => /[\\/]quicklauncher-desktop$/.test(parts.slice(2).join(" ")));
  if (!instances.length) return;
  const [pid, , ...path] = instances[0];
  ensure(instances.length === 1 && path.join(" ") === binary, "请先退出其他目录中的 QuickLauncher");
  ensure(!processes.some(([, parent]) => parent === pid), "请先停止 QuickLauncher 管理的服务");
  return pid;
}

function install(version, source) {
  mkdirSync(applications, { recursive: true });
  const stage = mkdtempSync(join(applications, ".ql-install-"));
  const staged = join(stage, app);
  const backup = join(homedir(), "Library/Application Support/QuickLauncher Backups", String(Date.now()), app + ".bak");
  try {
    run("ditto", source, staged);
    verifyApp(staged, version);
    run("diff", "-qr", source, staged);
    const pid = launcher();
    if (pid) {
      run("osascript", "-l", "JavaScript", "-e", 'ObjC.import("AppKit"); $.NSRunningApplication.runningApplicationWithProcessIdentifier(' + pid + ').terminate');
      for (let i = 0; i < 20 && launcher(); i++) run("sleep", "0.25");
      ensure(!launcher(), "旧版未退出，已取消替换");
    }
    if (existsSync(destination)) {
      mkdirSync(dirname(backup), { recursive: true });
      renameSync(destination, backup);
      console.log("旧版备份", backup);
    }
    try {
      renameSync(staged, destination);
      run("open", destination);
      for (let i = 0; i < 20; i++) {
        run("sleep", "0.5");
        const active = launcher();
        if (active && output("osascript", "-l", "JavaScript", "-e", 'ObjC.import("AppKit"); $.NSRunningApplication.runningApplicationWithProcessIdentifier(' + active + ').isFinishedLaunching') === "true") {
          console.log("本机启动成功", destination, version);
          return;
        }
      }
      throw new Error("新版未完成启动");
    } catch (error) {
      if (!launcher() && existsSync(backup)) {
        if (existsSync(destination)) renameSync(destination, staged);
        renameSync(backup, destination);
        run("open", destination);
      }
      throw error;
    }
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

if (resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error("发布流程中止：", error.message);
    process.exitCode = 1;
  }
}
