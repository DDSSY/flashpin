# 闪贴 (FlashPin)

轻量、高性能的 Windows 原生截图、贴图、PP-OCRv6 文字识别与 AI 翻译工具（Rust 构建）。

## 核心特性

- **极速截图与智能选区**：支持 Windows 窗口/控件识别，以及基于截图图像梯度的 **Visual Edge Snapping** 像素边缘吸附。
- **高颜值贴图**：透明无闪烁贴图窗口、滚轮缩放/调透明度、**多贴图边缘磁吸对齐**、**50% 叠图对比模式**。
- **本地 PP-OCRv6 识别 + 敏感信息自动打码**：默认启用 ONNX Runtime **DirectML GPU 加速**（自动回退 CPU），支持弹窗识字与一键 **自动识别打码**（手机号、身份证、邮箱、API Key / Token 等）。
- **AI 翻译与原位覆盖**：兼容 OpenAI Chat Completions 接口，支持翻译结果悬浮查看与原位覆盖导出。
- **标注美化与长截图**：支持序号标号、聚光灯、马赛克/模糊、一键 **Mockup 圆角阴影卡片美化**，以及带侧边栏去重与自动方向判定（向下/向右）的长截图拼接。
- **增量热更新**：内置 GitHub Releases 自动更新与国内镜像容错回退，支持 SHA-256 严格校验并保留用户配置、历史与本地 OCR 模型。

## 仓库与发布

- 项目主页：`https://github.com/DDSSY/flashpin`
- 自动发布工作流：[`.github/workflows/release.yml`](.github/workflows/release.yml)（推送 `v*.*.*` 标签或手动触发 `workflow_dispatch` 即可自动构建并发布 Setup 安装包、绿色便携包、热更新增量包、`latest.json` 与 `SHA256SUMS.txt`）

## 本地开发与构建

```powershell
# 1. 下载 PP-OCRv6 与 ONNX Runtime 运行时资源
.\scripts\setup-paddle-ocr.ps1

# 2. 运行测试与代码检查
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked

# 3. 打包本地发布产物（便携版、热更新包、Inno Setup 安装包与 latest.json）
.\scripts\package-release.ps1 -RepoSlug "DDSSY/flashpin"
```
