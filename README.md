<div align="center">
  <img src="./crates/pin-ui/assets/app_icon_256.png" width="96" height="96" alt="FlashPin Logo" />
  <h1>闪贴 (FlashPin)</h1>
  <p><strong>轻量、高性能的 Windows 原生截图、贴图、PP-OCRv6 本地识字与 AI 翻译工具（Rust 构建）</strong></p>
  <p>
    <a href="https://github.com/DDSSY/flashpin/releases/latest"><img src="https://img.shields.io/github/v/release/DDSSY/flashpin?style=flat-square&color=2563eb" alt="Latest Release" /></a>
    <img src="https://img.shields.io/badge/Platform-Windows%20x64-0078d4?style=flat-square" alt="Windows x64" />
    <img src="https://img.shields.io/badge/Built%20With-Rust-orange?style=flat-square" alt="Built with Rust" />
    <a href="https://github.com/DDSSY/flashpin/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/DDSSY/flashpin/release.yml?branch=main&style=flat-square" alt="Release CI" /></a>
  </p>
</div>

---

## 下载与安装

前往 [**GitHub Releases 最新版本页面**](https://github.com/DDSSY/flashpin/releases/latest) 下载：

| 安装包 / 压缩包 | 适用场景 | 说明 |
| :--- | :--- | :--- |
| **`flashpin-v*-win64-setup.exe`** | 普通安装（推荐） | 标准 Windows 安装向导，支持桌面快捷方式、开始菜单、开箱即用与静默升级 |
| **`flashpin-v*-win64-portable.zip`** | 绿色便携 / U 盘 | 解压即用，内含完整主程序与 PP-OCRv6 / ONNX Runtime 运行时；附带 `install.ps1` / `uninstall.ps1` |
| **`flashpin-v*-win64-app-only.zip`** | 客户端增量热更新 | 仅含 `flashpin.exe` 主程序（~5 MB），供设置页自动热更新下载覆盖 |

> 完整版本历史与改动详情请查看 [**CHANGELOG.md**](./CHANGELOG.md)。

---

## 核心功能介绍

### 1. 极速截图与智能选区
- **多屏与高分屏原生支持**：支持多显示器、混合 DPI 与负坐标虚拟桌面，支持 HDR 屏幕（`RGBA16F`）色调映射还原真实观感。
- **Win32 + UIA 窗口与控件识别**：自动过滤幽灵窗口/遮挡层，精准识别桌面窗口、子控件及浏览器内容区域；支持按层级切换父/子区域。
- **Visual Edge Snapping 图像梯度边缘吸附**：对原生 UIA 无法识别的网页卡片、自绘控件、游戏/图片内容，自动基于图像梯度提取紧致边缘并磁吸对齐。
- **像素级放大镜**：选区拖拽与调色时实时显示局部像素放大视图与精确坐标/色值（HEX）。

### 2. 无闪高颜值贴图
- **零闪烁平滑贴图**：截图确认贴图后无缝平滑过渡为独立置顶窗口，支持保留原生背景与边缘投影。
- **效率交互**：滚轮直接缩放贴图大小，`Ctrl + 滚轮` 调节窗口透明度，支持旋转、水平/垂直翻转与鼠标穿透。
- **多贴图边缘磁吸对齐**：拖动贴图靠近其他贴图或屏幕工作区边缘时自动吸附对齐，多图对比更整洁。
- **50% 叠图对比模式**：右键一键切换至半透明叠图对比状态，方便 UI 走查、设计稿像素级核对。
- **剪贴板直贴与跨应用拖拽发送**：支持一键将剪贴板图片或文本直接生成桌面贴图窗口（默认快捷键 `F3`），并支持通过贴图悬停栏、`Ctrl + 拖动` 或历史窗口将原图直接拖往微信、钉钉、浏览器等外部应用（OLE `CF_HDROP`）。

### 3. 本地离线 PP-OCRv6 识字与自动打码
- **PP-OCRv6 + ONNX Runtime（默认 DirectML GPU 加速）**：内置本地轻量 ONNX 模型，支持核显/独显 DirectML 加速并自动回退 CPU；开启常驻预热后二次识别秒级出结果。
- **弹窗识字与搜索复制**：独立可拖拽 Fluent 风格 OCR 弹窗，支持关键词检索、一键复制全部或划词局部复制，并支持二维码识别。
- **敏感信息一键自动打码**：基于 OCR 行/词级检测框自动识别 **手机号、身份证号、邮箱地址、IP 地址、API Key / Token** 等敏感信息并精准生成模糊/马赛克遮罩，支持贴图与截图界面一键触发。

### 4. AI 翻译与原位译文覆盖
- **兼容 OpenAI Chat Completions 接口**：支持自定义 API Base URL、API Key 与模型，设置页内置**一键测试连接**按钮。
- **悬浮翻译与智能缓存**：支持快速批处理与流式翻译输出，内置本地译文缓存避免重复请求浪费额度。
- **原位覆盖与烘焙导出**：自动采样原文背景色并匹配高对比度字体覆盖译文；开启「原位覆盖」后，复制图片与保存导出将直接输出覆写译文后的成图。

### 5. 专业标注、水印美化、长截图与有声区域录屏
- **紧凑分组工具栏与丰富标注**：采用单行同类归组悬浮条，提供矩形、椭圆、箭头、画笔、荧光笔、序号标号、聚光灯、**局部放大镜（Loupe 2x–4x）**、文字、马赛克与高斯模糊，支持撤销/重做与控点拖拽编辑。
- **一键 Mockup 美化与自定义文字水印**：自动为截图或贴图添加渐变背景、圆角外框、macOS/Win11 标题栏与柔和投影，并支持斜向平铺/角标动态日期时间水印（截图与贴图右键均可一键开关）。
- **智能长截图拼接**：支持自动滚动或手动滚动，自动识别向下/向右拼接方向，并自动剔除页面右侧滚动条与左侧固定导航/侧边栏干扰。
- **有声区域录屏（GIF / H.264 + AAC MP4）**：支持选区录制动图或高清视频，MP4 模式支持 WASAPI 系统内录与麦克风实时混音（AAC 音轨），可选鼠标点击高亮与按键提示 HUD。
- **截图与 OCR 历史记录**：本地保存截图、贴图、长图历史及 OCR 文本索引，支持按类型筛选与关键词搜索快速回溯。

### 6. 内置增量热更新与国内镜像容错
- 内置 GitHub Releases 清单检测与 SHA-256 严格校验更新机制，仅下载 ~5 MB 主程序包并原子替换重启，完整保留所有设置、历史记录与本地 OCR 模型。
- 针对网络访问 GitHub Releases 受限场景，内置多路国内镜像（`ghfast.top` / `gh-proxy.org`）自动回退，且对每个候选源均严格执行 SHA-256 与 ZIP 完整性校验。

---

## 默认快捷键速查

所有全局快捷键均可在「系统托盘右键 → 设置 → 快捷键」中自定义：

| 功能 | 默认快捷键 | 说明 |
| :--- | :--- | :--- |
| 发起截图 | `Ctrl + Alt + S` | 进入全屏选区与标注模式 |
| 截图并立即 OCR | `Ctrl + Alt + O` | 框选区域后直接执行 PP-OCRv6 识字 |
| 贴图剪贴板内容 | `F3` | 将剪贴板中的图片或文本直接贴到桌面 |
| 隐藏 / 显示全部贴图 | `Shift + F3` | 一键切换所有贴图窗口显示状态 |
| 区域录屏 | `Ctrl + Alt + G` | 框选区域录制 GIF 或 MP4 |

---

## 配置与数据存储说明

- **便携模式**：若 `flashpin.exe` 同级目录下存在 `config.json`，配置将优先读写该文件（适合解压版随身携带）。
- **标准安装 / 默认目录**：
  - 配置文件：`%APPDATA%\FlashPin\config.json`
  - 历史记录与索引：`%APPDATA%\FlashPin\history\`
  - 本地 OCR 模型与运行时：`%LOCALAPPDATA%\FlashPin\models\`（便携版亦支持同目录 `models\`）

---

## 工程结构与本地构建

项目基于 Rust Workspace 组织，包含 7 个核心 Crate：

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

---

## 发布与自动化 CI

- 仓库：https://github.com/DDSSY/flashpin
- 发布工作流：[`.github/workflows/release.yml`](.github/workflows/release.yml)（推送 `v*.*.*` 标签或手动触发 `workflow_dispatch` 时，自动在 Windows Runner 上运行测试、构建、生成 Setup 安装包并挂载 Release 资产与 `latest.json`）
