# 更新日志 (Changelog)

所有面向用户的版本更新、新特性、体验优化与问题修复均记录在此文件中。

---

## [v1.1.0] - 2026-12-11

### 新增功能 (Features)
- **PP-OCRv6 DirectML GPU 加速**：`PaddleOnnxOcrEngine` 默认启用 ONNX Runtime DirectML 硬件加速，GPU 初始化失败时自动无缝回退 CPU，显著提升识字响应速度；支持在「设置 → OCR 与翻译」开关控制。
- **敏感信息一键自动打码**：基于 OCR 文本框精准定位手机号、身份证号、邮箱、IPv4 地址及 API Key / Token 等敏感凭证，支持在截图标注栏及贴图右键菜单一键生成安全打码遮罩。
- **一键 Mockup 卡片美化**：为截图或贴图自动包裹渐变背景、圆角边框、macOS 样式标题栏与柔和阴影，适合直接分享或写文档配图。
- **贴图边缘磁吸对齐与 50% 叠图对比模式**：贴图拖拽靠近兄弟贴图边缘或屏幕工作区边缘时自动磁吸对齐；贴图右键新增「50% 叠图对比」切换开关，方便像素级走查。
- **Visual Edge Snapping 图像梯度边缘吸附**：在 Win32/UIA 窗口探测之外新增基于像素梯度的紧致边框识别，让网页卡片、自绘 UI 组件等也能一键智能选区。
- **长截图横向拼接与固定侧边栏去重**：支持向下与向右自动方向检测（及 CLI `--direction` 参数），并在纵向拼接时自动剔除宽侧边栏固定导航与右侧滚动条干扰。
- **内置 GitHub Releases 增量热更新与国内镜像回退**：默认接入 `DDSSY/flashpin` 官方 `latest.json` 更新源，自动串联 `ghfast.top` / `gh-proxy.org` 镜像容错并严格校验 SHA-256、ZIP CRC-32 与可执行文件头。

### 优化与工程改进 (Improvements & CI)
- **Windows 双工具链资源编译**：`crates/app/build.rs` 同时兼容本地 MinGW `windres.exe` 与 GitHub Actions `windows-latest` MSVC `rc.exe`。
- **完整品牌重塑**：全面统一应用名称为 **闪贴 (FlashPin)**，更新现代化圆角图标与透明托盘/窗口视觉体验，支持从旧版 `pixpin-rs` 配置目录无缝迁移。
- **自动化发布流水线**：新增 `.github/workflows/release.yml` 与 `scripts/package-release.ps1`，推送 `v*.*.*` 标签即可自动产出 `setup.exe` 安装包、`portable.zip` 便携包、`app-only.zip` 热更新包、`latest.json` 与 `SHA256SUMS.txt`。

---

## [v1.0.0] - 2026-12-09

### 初始发布 (Initial Release)
- 实现基于 Rust 的 Windows 原生截图、无闪桌面贴图、Fluent UI 设置页与截图/OCR 历史记录窗口。
- 集成原生 PP-OCRv6 离线识字（常驻预热服务）、二维码识别与 OpenAI 兼容接口 AI 翻译（支持悬浮翻译卡、原位译文覆盖与烘焙导出）。
- 提供全套标注工具（矩形、椭圆、箭头、画笔、荧光笔、序号标号、聚光灯、文字、马赛克、模糊）、GIF / H.264 MP4 区域录屏及基础长截图拼接能力。
