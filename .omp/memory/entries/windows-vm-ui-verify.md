---
id: windows-vm-ui-verify
kind: gotcha
summary: 在 zero-pc 的 Windows VM 验收桌面界面：cargo-xwin 交叉编译须加 target-feature=+crt-static 否则启动报 0xC0000135；GUI 用 schtasks /IT 在交互会话启动，virsh screenshot 取屏，bash heredoc 里的 ssh 要加 -n
anchors: []
verified: 2026-12-28
---
结论：zero-pc 有 KVM 与已装好的 Win10 镜像（`/var/lib/libvirt/images/win10.qcow2`，SSH 用 zero-pc 的密钥），可用 `qemu-img create -b win10.qcow2` 建一次性 overlay 域做真机 UI 验收。

原因与坑：
- 交叉编译：`~/pr512/cargo-xwin build --target x86_64-pc-windows-msvc --bin nsh-app-fluxmail`（先 `rustup target add x86_64-pc-windows-msvc`），必须设 `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-feature=+crt-static"`，否则动态 CRT 缺失，进程以 -1073741515 退出。
- 启动：SSH 会话是 session 0，无桌面/DWM，应用起不了窗口；用 `schtasks /Create /IT` 注册任务再 `/Run` 才会进入已登录的桌面会话。冷启动到窗口出现约需 8–10 秒。
- 取屏：`virsh -c qemu:///system screenshot <域> /tmp/x.ppm` 输出其实是 PNG；PowerShell `CopyFromScreen` 在 SSH 会话里会报句柄无效。
- 输入：用同一 `/IT` 任务跑一段 PowerShell（SetCursorPos/mouse_event + SendKeys）驱动鼠标键盘；点击后窗口才成为前台，SendKeys 才能打进 WebView/输入框。
- 脚本：在 `ssh zero-pc bash -s <<EOF` 里连续写多个 ssh/scp 时，先前的 ssh 会吞掉 heredoc 剩余 stdin，必须给每个 ssh 加 `-n`、scp 加 `< /dev/null`。
- 图标路径 `CARGO_MANIFEST_DIR/assets/icon/windows/FluxMail.ico` 与 `asset:/@nsh-app-fluxmail/icon/square.png` 在裸 exe 下缺失，仅警告。

证据：2026-12-28 用 `fluxmail-win` 域验证 Windows 通知浮层（预览/复制验证码/回复撤销/已发送/深色模式）。
