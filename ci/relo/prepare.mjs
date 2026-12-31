// Materialize the desktop fork in a disposable checkout. Keep upstream assets,
// mobile package IDs, on-wire names and cloud endpoints intact in the source tree.
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";

process.chdir(fileURLToPath(new URL("../../", import.meta.url)));
const env = process.env;
if (env.VITE_RELO_DESKTOP !== "1" || env.KUKU_COMMUNITY_BUILD !== "1" ||
    env.KUKU_OFFICIAL_RELEASE === "1" || (existsSync(".git") && env.GITHUB_ACTIONS !== "true")) {
  throw new Error("Use the Relo community profile in a disposable source export or CI checkout.");
}

const read = path => readFileSync(path, "utf8");
const saveJSON = (path, value) => writeFileSync(path, JSON.stringify(value, null, 2) + "\n");
const configPath = "src-tauri/tauri.conf.json";
const config = JSON.parse(read(configPath));
assert.equal(config.identifier, "com.kukuvm.remote", "Expected a fresh desktop checkout");
const identifier = "io.github.consttime.relodesktop";
const cameraClass = "A2F8B9A4-E96F-4200-B933-AFCC197DD3A7";
const version = read("VERSION").trim();
assert.match(version, /^\d+\.\d+\.\d+\.\d+$/);

// Distinct installer, data and service names keep upgrades away from a user's
// existing installation. The Windows camera DLL and the host need the same CLSID.
function desktopNames(text) {
  return text
    .replaceAll("KuKu 远程（KuKu Remote）", "Relo")
    .replace(/KuKu Remote\b|KuKu ?(?:远程|遠端)/g, "Relo")
    .replace(/Relo(?=[\u4e00-\u9fff])/g, "Relo ")
    .replaceAll("kuku remote", "relo")
    .replaceAll("KuKuRemote", "ReloDesktop")
    .replaceAll("kuku-remote-app", "relo-desktop")
    .replaceAll("KuKu Camera", "Relo Camera")
    .replaceAll("KuKuCamera", "ReloCamera")
    .replaceAll("665E7F39-70E0-475B-B166-BEDD94D5C6DD", "6F08AF1A-997B-4EBA-B9C0-14FF2E2391C7")
    .replaceAll("EBFE1E4A-F941-4187-A1F3-CC7A78E0F19C", cameraClass)
    .replaceAll("ebfe1e4a_f941_4187_a1f3_cc7a78e0f19c", cameraClass.toLowerCase().replaceAll("-", "_"));
}

config.productName = "Relo";
config.mainBinaryName = "relo-desktop";
config.identifier = identifier;
config.bundle.publisher = "Const-Time";
config.bundle.macOS.bundleVersion = String(Number(version.split(".").at(-1)));
config.bundle.windows.nsis.installerHooks = "windows/relo-hooks.nsh";
saveJSON(configPath, JSON.parse(desktopNames(JSON.stringify(config))));
copyFileSync("ci/relo/hooks.nsh", "src-tauri/windows/relo-hooks.nsh");

// Only desktop-local identifiers change. Cross-device protocol and mobile IDs
// (including those used to recognize a peer running the upstream client) stay put.
const localIDs = new Set([
  "backend/src/autostart.rs", "backend/src/desktop_host_macos.rs",
  "backend/src/macos_camera.m", "backend/src/macos_capture.m",
  "backend/src/win_service.rs", "crate/src/portable.rs",
]);
for (const path of [
  ...localIDs, "index.html", "src/utils/settingsOutline.ts", "src-tauri/Info.plist",
  "src-tauri/tauri.macos.conf.json", "src-tauri/tauri.windows.conf.json",
  "src-tauri/windows/camera.wxs",
  "src-tauri/src/lib.rs", "src-tauri/src/commands.rs", "src-tauri/src/tray_i18n.rs",
  "src-tauri/src/mcp.rs", "backend/src/desktop_host_windows.rs",
  "backend/src/win_vdd.rs", "backend/src/win_vdd/output.rs",
  "backend/src/camera_uplink/windows.rs", "windows-camera/src/lib.rs",
  "backend/src/ota_rollback.rs", "crate/src/pty/mod.rs", "crate/src/shortcut.rs",
]) {
  let text = desktopNames(read(path));
  if (localIDs.has(path)) text = text.replaceAll("com.kukuvm.remote", identifier);
  if (path === "backend/src/win_service.rs") {
    text = text.replaceAll('norm.contains("kuku")', 'norm.contains("relodesktop")');
    assert.ok(text.includes('"ReloDesktopService"'));
    assert.ok(text.includes('norm.contains("relodesktop")'));
  }
  if (path === "src-tauri/src/commands.rs") {
    text = text.replace("application_id: flavor.application_id().to_owned()", 'application_id: "' + identifier + '".to_owned()');
    assert.ok(text.includes('application_id: "' + identifier + '"'));
  }
  if (path === "crate/src/shortcut.rs") {
    text = text.replace("com.kukuvm.remote.app.", identifier + ".app.");
  }
  writeFileSync(path, text);
}

const manifest = JSON.parse(read("public/manifest.webmanifest"));
saveJSON("public/manifest.webmanifest", { ...manifest, name: "Relo", short_name: "Relo", description: "Relo Remote Desktop" });
for (const file of readdirSync("src/i18n/locales").filter(n => n.endsWith(".json"))) {
  const path = "src/i18n/locales/" + file;
  // Keep references to the upstream mobile app, accounts and OAuth console.
  const localized = read(path).split("\n").map(line =>
    /^\s*"(?:accountQrHint|accountConsole|ssoControlCenterBtn|ssoLoginSuccessToast|qrLoginDesc|qrSignInPhoneFirst|iosFilesAppTip|androidA11yMissingHint)":/.test(line)
      ? line : desktopNames(line)
  ).join("\n");
  assert.equal(JSON.parse(localized).app.brand, "Relo", file);
  writeFileSync(path, localized);
}

const cli = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
function icons(source, ...options) {
  execFileSync(process.execPath, [cli, "icon", source, ...options], { stdio: "inherit" });
}
copyFileSync("ci/relo/icon.svg", "public/icon.svg");
icons("ci/relo/icon.svg", "-o", "src-tauri/icons");
icons("ci/relo/tray.svg", "-p", "64", "-o", "target/relo-tray");
copyFileSync("target/relo-tray/64x64.png", "src-tauri/icons/tray-icon-macos-template.png");
assert.ok(read("windows-camera/src/lib.rs").includes(cameraClass));
assert.ok(read("src-tauri/windows/camera.wxs").includes(cameraClass));
assert.ok(read("src-tauri/windows/relo-hooks.nsh").includes(cameraClass));
console.log("Prepared Relo desktop", version, identifier);
