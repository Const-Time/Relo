# Relo desktop builds

In [CI and desktop builds](https://github.com/Const-Time/Relo/actions/workflows/ci.yml), choose **Run workflow** and select **relo**. The same profile runs on a push to `main` with both `[relo]` and `[only:macos,windows]` in the commit message. These jobs have read-only repository permissions. They upload test artifacts for 14 days.

1. The frontend job prepares Relo in a disposable checkout, runs the tests and shares the built UI with the two packaging jobs.
2. Each platform builds from that same UI with `KUKU_COMMUNITY_BUILD=1`. The Windows x64 installer contains the camera DLL. The Apple Silicon ZIP contains `Relo.app` with an ad hoc signature.
3. Check the SHA-256 values on the run page before publishing the files. Use a `desktop-vX.Y.Z.BBB` tag matching `VERSION` for Relo previews. Tags starting with `v` are reserved for the upstream signing workflow.

## 本地构建

在 Windows 的 Git Bash 或 macOS 终端中，从干净提交导出一次性构建目录。准备脚本只改这个副本里的桌面应用名、图标和安装配置。常规开发目录仍使用上游配置。

```bash
set -euo pipefail
export RELO_SOURCE_REVISION="$(git rev-parse --short=10 HEAD)"
work="$(mktemp -d)"
git archive HEAD | tar -xf - -C "$work"
cd "$work"
export VITE_RELO_DESKTOP=1 KUKU_COMMUNITY_BUILD=1 KUKU_BUNDLE_PROFILE=offline-full
pnpm install --frozen-lockfile
node ci/relo/prepare.mjs
node scripts/fetch-official-plugins.mjs --profile offline-full
pnpm run build
case "$(uname -s)" in
  Darwin) rustup target add aarch64-apple-darwin
          bash scripts/package-desktop-preview.sh macos-arm64 ;;
  MINGW*|MSYS*) bash scripts/package-desktop-preview.sh windows-x64 ;;
esac
```

构建需要 Node.js 22、pnpm 9、Rust stable 和对应系统的 Tauri 构建环境。Windows 还需将 7-Zip 的 `7z` 加入 PATH。产物位于导出目录下的 `target/desktop-preview/`。
