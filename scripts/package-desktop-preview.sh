#!/usr/bin/env bash
# Build the community desktop app from the exact dist/ produced by the UI gate.
set -euo pipefail
cd "$(dirname "$0")/.."

platform="${1:-}"
target_dir="${CARGO_TARGET_DIR:-target}"
out=target/desktop-preview
revision="$(git rev-parse --short=10 HEAD)"
mkdir -p "$out"
export KUKU_COMMUNITY_BUILD=1
entry="$(node -p 'require("./dist/kuku-ui-entry.json").entryJs')"
test -s "dist/$entry"
config='{"build":{"beforeBuildCommand":""}}'

case "$platform" in
  macos-arm64)
    export MACOSX_DEPLOYMENT_TARGET=12.3
    pnpm exec tauri build --ci --target aarch64-apple-darwin --bundles app -c "$config" -- --locked
    app="$target_dir/aarch64-apple-darwin/release/bundle/macos/KuKu Remote.app"
    binary="$app/Contents/MacOS/kuku-remote-app"
    codesign --verify --deep --strict "$app"
    codesign -d --entitlements - --xml "$app" > "$out/entitlements.plist"
    test "$(plutil -extract 'com\.apple\.security\.device\.camera' raw "$out/entitlements.plist")" = true
    test "$(plutil -extract NSCameraUseContinuityCameraDeviceType raw "$app/Contents/Info.plist")" = true
    plutil -extract NSCameraUsageDescription raw "$app/Contents/Info.plist" >/dev/null
    archs="$(lipo -archs "$binary")"
    if [[ "$archs" != arm64 ]]; then
      echo "Expected an arm64 Mac app, got '$archs' in $binary" >&2
      exit 1
    fi
    package="$out/KuKu-macOS-arm64-$revision.zip"
    ditto -c -k --sequesterRsrc --keepParent "$app" "$package"
    unzip -tq "$package"
    ;;
  windows-x64)
    # Overriding beforeBuildCommand also skips the camera build on Windows.
    node scripts/build-windows-camera.mjs
    pnpm exec tauri build --ci --bundles nsis -c "$config" -- --locked
    installers=("$target_dir"/release/bundle/nsis/*-setup.exe)
    test "${#installers[@]}" -eq 1
    package="$out/KuKu-Win11-x64-$revision-setup.exe"
    cp "${installers[0]}" "$package"
    unpack="$(mktemp -d "$out/unpack.XXXXXX")"
    trap 'rm -rf "$unpack"' EXIT
    7z x -y "-o$unpack" "$package" >/dev/null
    binary="$unpack/kuku-remote-app.exe"
    cmp src-tauri/windows/camera/kuku_camera.dll "$unpack/camera/kuku_camera.dll"
    ;;
  *)
    echo "Usage: $0 macos-arm64|windows-x64" >&2
    exit 2
    ;;
esac

# Tauri embeds the frontend assets under their hashed paths. Fail on a stale cache.
LC_ALL=C grep -aFq "/$entry" "$binary" || { echo "Missing UI entry $entry in $binary" >&2; exit 1; }
if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  echo "path=$package" >> "$GITHUB_OUTPUT"
fi
echo "$package"
