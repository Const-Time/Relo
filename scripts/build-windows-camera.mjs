// Run before bundling the full desktop host. Cargo JSON also handles custom
// target directories and explicit Tauri targets without guessing output paths.
import { spawnSync } from "node:child_process";
import { copyFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const target = process.env.TAURI_ENV_TARGET_TRIPLE || "x86_64-pc-windows-msvc";
if (!/^(x86_64|aarch64)-pc-windows-(msvc|gnullvm)$/.test(target)) {
  throw new Error("The KuKu camera source needs a 64-bit Windows target.");
}
const build = spawnSync("cargo", [
  "build", "-p", "kuku-camera", "--release", "--locked", "--target", target,
  "--message-format=json-render-diagnostics",
], { cwd: root, stdio: ["ignore", "pipe", "inherit"], encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
if (build.error) throw build.error;
if (build.status !== 0) process.exit(build.status ?? 1);
const dll = build.stdout.trim().split(/\r?\n/).map(line => JSON.parse(line))
  .find(msg => msg.reason === "compiler-artifact" && msg.target?.name === "kuku_camera")
  ?.filenames.find(file => file.endsWith(".dll"));
if (!dll) throw new Error("Cargo did not produce kuku_camera.dll");
copyFileSync(dll, new URL("../src-tauri/windows/camera/kuku_camera.dll", import.meta.url));
