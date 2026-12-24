import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

if (process.platform !== "darwin" || process.arch !== "arm64")
  throw new Error("目前仅支持在 Apple 芯片 Mac 上构建更新包");

const { version, plugins } = JSON.parse(readFileSync("src-tauri/tauri.conf.json"));
const key = join(homedir(), ".tauri", "quicklauncher.key");
if (readFileSync(key + ".pub", "utf8").trim() !== plugins.updater.pubkey)
  throw new Error("签名公钥与应用配置不符");

execFileSync("tauri", [
  "build", "--bundles", "app", "--config",
  JSON.stringify({ bundle: { createUpdaterArtifacts: true } }),
], {
  stdio: "inherit",
  env: { ...process.env, TAURI_SIGNING_PRIVATE_KEY: key, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "" },
});

const dir = "src-tauri/target/release/bundle/macos";
const archive = "QuickLauncher.app.tar.gz";
const signature = readFileSync(join(dir, archive + ".sig"), "utf8").trim();
const url = `https://github.com/sheldon0112/QuickLauncher/releases/download/v${version}/${archive}`;
writeFileSync(join(dir, "latest.json"), JSON.stringify({
  version,
  platforms: { "darwin-aarch64": { url, signature } },
}, null, 2) + "\n");
