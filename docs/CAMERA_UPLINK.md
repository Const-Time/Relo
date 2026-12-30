# 从 Mac 共享 iPhone 摄像头到 Windows 11

Mac 通过系统的连续互通相机使用 iPhone。Windows 应用从 `KuKu Camera` 请求画面时，Mac 才打开选定的摄像头。最后一个应用停止请求画面后，Mac 关闭摄像头并回到待命。麦克风需单独开启。

## 首次设置

1. **两端都升级到支持按需共享的完整版**。Windows 11 x64 请运行完整安装程序，更新主程序和虚拟相机组件。升级前退出占用虚拟相机的应用和上一版 KuKu。新版本使用 `krp.camera.h264.v2`，与旧版配合时不会退回持续采集模式。
2. Windows 上打开 KuKu 的「设置 → 安全与权限」，搜索「摄像头」，打开「允许远程摄像头」。此项默认关闭。确认 Windows 的「隐私和安全性 → 相机」允许目标应用和桌面应用访问摄像头。
3. 在 Mac 上确认系统能选择 iPhone。可先用 FaceTime 的「视频」菜单检查设备列表，再退出占用相机的应用。通常需要两台设备登录同一 Apple 账户，开启蓝牙和 Wi-Fi，将 iPhone 锁屏并靠近 Mac。具体系统版本、机型和连接条件见 [Apple 的连续互通相机说明](https://support.apple.com/zh-cn/102546)。
4. 从 Mac 进入 Windows 远程桌面，点击顶部工具栏的「共享摄像头」。首次使用时允许 KuKu 访问摄像头。确认电脑和摄像头名称，选择 720p 或 1080p。iPhone 尚未出现时可以刷新。
5. 如希望重连时自动待命，勾选「下次连接这台电脑时自动待命」。此选项仅对身份已验证且密钥已固定的电脑显示，默认不勾选。点击「开启按需共享」。
6. Windows 上选择名称含 `KuKu Camera` 的设备。部分应用会附加 `Windows Virtual Camera`，或者只在启动时枚举相机，可以在开启待命后重新打开选择器或应用。

## 使用与停止

- 工具栏的摄像头带小时钟表示**待命**。此时 Windows 可列出虚拟相机，Mac 没有开启摄像头或编码器，也不发送视频。已保存的自动待命设置会在重新进入这台电脑的同一桌面时恢复，无需再次选择相机。
- 在 Mac 全屏时切到其他窗口或桌面，KuKu 会暂停后台画面渲染，保留当前摄像头会话所需的远程桌面订阅。Windows 应用仍在取流时，iPhone 会继续工作。要结束拍摄，请关闭 Windows 预览或点 Mac 的摄像头按钮停止共享。
- 如果系统长时间挂起窗口导致会话超时，勾选过自动待命的桌面会在回到前台后重新验证授权、恢复待命。未勾选时，已经超时的共享需要手动开启。
- 关闭远程窗口后立刻重连同一桌面时，KuKu 会等旧会话退出，必要时短暂重试。等待期间不用重复点击。手动开启时可以点「取消」。若另一个窗口仍在待命或共享，KuKu 会保留该窗口的会话，提示占用发生在 Mac 还是 Windows。
- 远端应用请求视频时，Mac 显示**正在唤醒**。Windows 成功解码第一帧后才会显示**正在共享**。刚开始可能短暂显示黑屏。打开设备列表本身不会启动采集，自动预览、测试画面、后台持续取流的应用也会触发摄像头。
- 结束通话或关闭预览后，待最后一个应用停止请求视频，摄像头会自动关闭。应用若保留设备但不再请求画面，虚拟相机会等待约一秒再断开取流。若仍在共享，请确认没有其他应用或预览窗口取流。可在 Mac 点击工具栏按钮立即结束共享，同时取消这台电脑的自动待命。Windows 用户也可随时关闭「允许远程摄像头」。
- iPhone 临时掉线时，若同一个 Windows 预览仍在请求画面，KuKu 会自动重试连接原来选中的摄像头。重试间隔从半秒逐渐延长至 15 秒。停止取流就停止重试，KuKu 不会改用其他相机。若始终无法恢复，请检查手机状态、Mac 的「系统设置 → 隐私与安全性 → 摄像头」和连接条件。Windows 应用若已关闭预览，需要重新打开预览。可在选择窗口点击「取消自动待命」。

## 隐私和限制

- 仅支持当前已认证、已订阅且有桌面控制权限的加密会话。自动待命在 Mac 本地按主机 ID、已验证的主机公钥和桌面目标区分，保存设备 ID 和分辨率。首次设置不会为其他电脑开通访问。主机身份变化后需要重新选择。
- 同时只支持一个发送会话和一个接收会话。切换目标、断开、关闭共享窗口、被控端锁屏或撤销授权会结束本次共享。Windows 需求心跳和 Mac 窗口续期分别设有超时，连续约六秒未收到信号会结束共享。
- 当前 Windows 用户有相机权限的应用都可能使用这路视频。相机只在共享期间注册，使用 [Windows 11 Media Foundation 虚拟相机接口](https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera)。不接受虚拟相机的应用无法使用此功能。
- 默认 720p，可选 1080p，目标每秒 24 帧。网络拥堵或相机不支持所选档位时可改用 720p。此功能不会自动保存录像。Windows 无法创建相机时，请确认安装了完整组件、当前用户已登录且桌面已解锁、系统提供媒体功能并允许访问相机。

## 构建与验证

Windows 的常规 `pnpm tauri build` 会调用 `scripts/build-windows-camera.mjs`。如跳过 Tauri 的 `beforeBuildCommand`，需要先执行 `node scripts/build-windows-camera.mjs`。默认目标为 x64 MSVC。NSIS 和 WiX 安装程序将相机 DLL 放在安装目录的 `camera` 子目录并注册对应的 COM 类。安装和卸载均由安装程序负责。

Mac 版使用 AVFoundation 采集，VideoToolbox 编码。签名时保留 `src-tauri/camera.entitlements.plist` 中的相机权限。首条命令会通过本机加密回环连接测试旧窗口延迟退出、同一桌面重连和过期请求，模拟接收端始终保持待命。后续命令用合成像素验证编码。这些测试不会访问物理相机。

```sh
cargo test --locked -p kuku-remote-app --lib camera::
mkdir -p target
clang -fobjc-arc -Wall -Werror -mmacosx-version-min=12.3 \
  -framework CoreMedia -framework Foundation -framework AVFoundation \
  -framework VideoToolbox -framework CoreVideo backend/tests/macos_camera.m \
  -o target/mac-camera-test
target/mac-camera-test 720 > target/camera-720.h264
target/mac-camera-test 1080 > target/camera-1080.h264
```

Windows 端可在未安装相机的情况下分别验证 COM 媒体源、命名管道取帧和 H.264 解码。

```powershell
cargo test --locked -p kuku-camera
cargo test --locked -p kuku-remote-backend --lib camera_uplink
```

在装有对应完整版本的 Windows 11 上，退出正在共享的会话，在已登录的普通用户桌面运行下面的测试。测试临时创建当前用户的虚拟相机，通过 Windows 系统相机服务读取 720p 和 1080p 合成画面，只打开本次测试创建的虚拟相机。

```powershell
cargo test --locked -p kuku-remote-backend --lib installed_camera_reads_through_frame_server -- --ignored --nocapture
```

最终联调需从 Mac 选择真实 iPhone。在 Windows 仅列出设备、开始预览、结束预览、再次预览时，检查手机依次保持空闲、启动、释放、再次启动，并在两档分辨率下确认画面变化。分别验证撤权、锁屏和断线后 Windows 不再显示原画面，Mac 释放摄像头。重连时，勾选了自动待命的同一台电脑应恢复待命，未勾选或已手动停止的应保持关闭。

在 Mac 全屏预览期间，用「调度中心」切到其他桌面，分别停留 2 秒和 10 秒，再切回来。确认预览继续更新、工具栏仍显示共享。关闭 Windows 预览后重复切换，手机应保持空闲。恢复期间手动停止共享，切窗或重连都不应重新激活摄像头。
