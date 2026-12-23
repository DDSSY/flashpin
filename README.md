<div align="center">
  <img src="./crates/pin-ui/assets/app_icon_256.png" width="96" height="96" alt="FlashPin Logo" />
  <h1>闪贴 (FlashPin)</h1>
  <p><strong>轻量、高性能的 Windows 原生截图、贴图、PP-OCRv6 本地识字与 AI 翻译工具（Rust 构建）</strong></p>
  <p>
    简体中文 | <a href="./README.en.md">English</a>
  </p>
  <p>
    <a href="https://github.com/DDSSY/flashpin/releases/latest"><img src="https://img.shields.io/github/v/release/DDSSY/flashpin?style=flat-square&color=2563eb" alt="Latest Release" /></a>
    <img src="https://img.shields.io/badge/Platform-Windows%20x64-0078d4?style=flat-square" alt="Windows x64" />
    <img src="https://img.shields.io/badge/Built%20With-Rust-orange?style=flat-square" alt="Built with Rust" />
    <a href="https://github.com/DDSSY/flashpin/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/DDSSY/flashpin/release.yml?branch=main&style=flat-square" alt="Release CI" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-red.svg" alt="License: MITNC-1.0" /></a>
  </p>
</div>

与 **Snipaste**、**PixPin**、**ShareX** 相比，闪贴主打 **Rust 原生低空闲内存 + 内置离线 PP-OCRv6 识字与敏感信息自动打码 + AI 原位译文覆盖 + D3D11 GPU 加速有声录屏**，在单个轻量客户端中兼顾日常截图效率与隐私控制。

## 下载与安装

前往 [Releases 页面](https://github.com/DDSSY/flashpin/releases/latest) 下载对应文件。**普通新用户请直接下载 `setup.exe`**：

| 安装包 / 压缩包 | 适用场景 | 体积参考（v2.2.0） | 说明 |
| :--- | :--- | :--- | :--- |
| **`flashpin-v*-win64-setup.exe`** | **普通安装（推荐）** | ~34.2 MB | 标准 Windows 安装向导，默认安装至 `%LOCALAPPDATA%\Programs\FlashPin`（无需管理员权限），支持桌面快捷方式、开始菜单与静默升级 |
| **`flashpin-v*-win64-portable.zip`** | 绿色便携 / U 盘 | ~36.6 MB | 解压即用，内含完整主程序与 PP-OCRv6 / ONNX Runtime 运行时；附带 `install.ps1` / `uninstall.ps1` |
| **`flashpin-v*-win64-app-only.zip`** | 仅客户端热更新 | ~5.09 MB | 仅含 `flashpin.exe` 主程序，供程序内增量热更新使用，**新用户请勿单独下载** |

### 系统前置条件

- **操作系统**：Windows x64（64 位架构）。
- **权限**：安装版配置为当前用户级安装（`PrivilegesRequired=lowest`），无需管理员权限。
- **硬件加速**：本地 PP-OCRv6 默认使用 DirectML GPU 加速，不支持时自动回退 CPU；MP4 录屏支持 D3D11 GPU NV12 硬件转换管线，不支持或启用叠加时自动回退 CPU NV12。
- **音频设备**：MP4 录屏支持 WASAPI 系统内录与麦克风混音；无音频设备时自动回退为纯画面录制。

### SmartScreen 拦截提示与 SHA-256 校验

当前发布安装包尚未进行代码签名，首次运行可能触发 Windows Defender SmartScreen 提示：

1. 请确认下载来源为本仓库官方 [Releases 页面](https://github.com/DDSSY/flashpin/releases)。
2. 建议先与同版本的 `SHA256SUMS.txt` 核对文件哈希（PowerShell）：
   ```powershell
   Get-FileHash .\flashpin-v2.2.0-win64-setup.exe -Algorithm SHA256
   ```
3. 确认哈希一致后，在 SmartScreen 弹窗中点击 **「更多信息」→「仍要运行」**。

## 核心功能介绍

### 1. 极速截图与智能选区
- 多屏 / 混合 DPI / 负坐标虚拟桌面与 HDR（RGBA16F）色调映射。
- Win32 Z-Order 与 UIA 窗口/控件层级识别（过滤幽灵窗口与遮挡层），支持视觉边缘吸附（Visual Edge Snapping）。
- 像素级放大镜（HEX 色值与坐标）。

### 2. 无闪高颜值贴图
- 零闪烁平滑贴图；滚轮缩放、`Ctrl + 滚轮` 调透明度、旋转/翻转、鼠标穿透。
- 多贴图边缘磁吸对齐与 50% 叠图对比模式。
- 剪贴板直贴与跨应用 OLE `CF_HDROP` 拖拽发送。

### 3. 本地离线 PP-OCRv6 识字与自动打码
- 基于 ONNX Runtime（默认 DirectML GPU 加速，自动回退 CPU），支持按需懒加载与空闲 3 分钟自动卸载以节省内存。
- Fluent 风格弹窗识字、搜索复制与二维码识别（`rqrr`）。
- 基于 OCR 检测框自动识别手机号、身份证号、邮箱、IP、API Key/Token 并自动打码。

### 4. AI 翻译与原位译文覆盖
- 兼容 OpenAI Chat Completions 接口（自定义 Base URL / API Key / 模型，默认模型 `gpt-4o-mini`，内置测试连接）。
- 流式/批处理悬浮翻译与本地缓存；自动采样背景色并原位覆盖译文，支持烘焙导出。

### 5. 专业标注、水印美化、长截图与有声区域录屏
- 紧凑分组工具栏：矩形、椭圆、箭头、画笔、荧光笔、序号、聚光灯、放大镜（Loupe 2x–4x）、文字、马赛克、高斯模糊。
- 一键 Mockup 美化与动态日期水印。
- 自动/手动长截图拼接（向下/向右，剔除滚动条与固定侧边栏，支持接缝微调与裁底快捷栏）。
- 区域录屏导出 GIF（脏矩形差分编码）或 H.264 + AAC MP4（WASAPI 系统内录与麦克风混音，可选鼠标点击高亮与按键 HUD，悬浮胶囊实时显示帧率与重录入口）。
- 本地截图与 OCR 历史索引搜索。

### 6. 内置增量热更新与国内镜像容错
- 基于 GitHub Releases `latest.json` 清单，仅下载 ~5 MB `app-only` 主程序包。
- 内置多路国内镜像（`https://ghfast.top/` / `https://gh-proxy.org/`）自动回退，并对下载包严格执行 SHA-256、ZIP CRC-32 与可执行文件 `MZ` 文件头校验。

## 默认快捷键速查

| 功能 | 默认快捷键 | 说明 |
| :--- | :--- | :--- |
| 发起截图 | `Ctrl + Alt + S` | 进入全屏选区与标注模式 |
| 截图并立即 OCR | `Ctrl + Alt + O` | 框选区域后直接执行 PP-OCRv6 识字 |
| 贴图剪贴板内容 | `F3` | 将剪贴板中的图片或文本直接贴到桌面 |
| 隐藏 / 显示全部贴图 | `Shift + F3` | 一键切换所有贴图窗口显示状态 |
| 区域录屏 | `Ctrl + Alt + G` | 框选区域录制 GIF 或 MP4 |

## 隐私与联网行为说明

- **离线优先**：截图、贴图、标注、长截图、录屏、二维码识别及 PP-OCRv6 本地识字均在本地完成。不配置 AI 翻译且关闭自动更新检查时，软件不会主动发起外部网络请求。
- **AI 翻译 API Key 存储**：`translate_api_url`、`translate_api_key`、`translate_model` 等配置以 **明文 JSON** 保存在 `config.json` 中（当前未启用 DPAPI 或系统密钥环加密）。请勿在共享或不受信任的设备上保存高权限 Key，也不要公开分享包含敏感字段的 `config.json`。
- **更新检查与镜像**：默认开启启动更新检查（`auto_check_update: true`）。程序启动 12 秒后请求 `https://github.com/DDSSY/flashpin/releases/latest/download/latest.json`；若发现新版本，**仅弹出桌面通知提醒**，不会在后台静默下载或安装。下载更新包时，镜像源仅用于传输发行包，客户端会强制验证 SHA-256、ZIP CRC-32 与 `MZ` 文件头。

### 如何关闭自动更新检查

打开 `config.json`（路径见下方「配置与数据存储说明」），将 `auto_check_update` 改为 `false` 并重启软件即可：

```json
{
  "auto_check_update": false
}
```

## 常见问题（FAQ）

- **Q：快捷键和其他软件冲突怎么办？**  
  默认注册 `Ctrl + Alt + S`、`Ctrl + Alt + O`、`F3`、`Shift + F3`、`Ctrl + Alt + G`。可在软件偏好设置中调整相关快捷键配置，或直接修改 `config.json` 后重启。
- **Q：从旧版 `PixPin-RS` 升级需要注意什么？**  
  `v2.1.2` 起加载配置时会自动将旧版 `PixPin-RS` 遗留的文件名模板前缀迁移为 `FlashPin_...`，并将默认保存目录从 `...\pixpin-rs` 迁移至 `Pictures\FlashPin`；`v1.1.0` 已支持无缝迁移旧版 `pixpin-rs` 配置目录。
- **Q：没有麦克风或音频设备时录屏会报错吗？**  
  不会。MP4 录屏在未检测到音频设备时会自动回退为纯画面录制。
- **Q：平时挂在后台占内存多吗？**  
  `v2.1.0` 起已优化空载策略：截图宿主进程（`--snip-host`）按需拉起并在空闲 90 秒后退出，OCR 引擎懒加载并在空闲 3 分钟后卸载。

## 配置与数据存储说明

- **便携模式**：`flashpin.exe` 同级目录下存在 `config.json` 时优先读写该文件。
- **标准安装 / 默认目录**：
  - 配置文件：`%APPDATA%\FlashPin\config.json`
  - 历史记录与索引：`%APPDATA%\FlashPin\history\`
  - 本地 OCR 模型与运行时：`%LOCALAPPDATA%\FlashPin\models\`（便携版亦支持同目录 `models\`）

## 工程结构与本地构建

- `crates/app`：主程序入口、托盘常驻、CLI 子命令、配置管理、历史索引、AI 翻译客户端与热更新器
- `crates/capture`：DXGI / GDI / WGC 抓屏、HDR 色调映射、长截图滚动拼接、GIF / MP4 录制
- `crates/region-detect`：Win32 Z-Order / UIA 窗口层级探测、遮挡剔除与图像梯度边缘吸附
- `crates/ocr`：PP-OCRv6（DBNet + SVTR/CTC）ONNX 推理、DirectML GPU 加速、敏感信息识别打码与二维码解析
- `crates/annotator`：矢量/像素标注栈、聚光灯/马赛克/模糊与 Mockup 美化渲染
- `crates/pin-ui`：Fluent UI 风格的截图选区遮罩、贴图窗口、右键菜单、设置中心、历史记录、录屏与长截图窗口
- `crates/input-hook`：Windows 全局快捷键注册与鼠标/键盘监听

### 本地开发构建

```powershell
# 1. 下载 PP-OCRv6 与 ONNX Runtime 运行时资源
.\scripts\setup-paddle-ocr.ps1

# 2. 代码格式化检查、静态检查与全量单元测试
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked

# 3. 打包本地发布产物（便携版、热更新包、Inno Setup 安装包与 latest.json）
.\scripts\package-release.ps1 -RepoSlug "DDSSY/flashpin"
```

## 发布与自动化 CI

仓库配置了 `.github/workflows/release.yml`：推送 `v*.*.*` 标签或手动触发 `workflow_dispatch` 时，GitHub Actions 会在 Windows Runner 上自动完成测试、构建、打包，并生成 `latest.json` 与 `SHA256SUMS.txt` 挂载至对应 Release。

## 开源协议

本项目采用 **MIT + NO CLAUDE License (MITNC-1.0)**（`LicenseRef-MITNC-1.0`）源码可用（source-available）协议授权，排除 Anthropic, PBC / Claude 的使用与训练权利，详见 [LICENSE](./LICENSE)。安全漏洞反馈与二进制校验说明请见 [SECURITY.md](./SECURITY.md)。
