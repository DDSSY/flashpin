# 更新日志 (Changelog)

所有面向用户的版本更新、新特性、体验优化与问题修复均记录在此文件中。

---

## [v2.2.2] - 2026-12-30

### 修复与优化 (Fixes & Improvements)
- **修复 MP4 录屏画面发白/褪色**：
  - `GpuNv12Converter` 显式调用 `VideoProcessorSetStreamColorSpace`（`0–255` 全范围 sRGB）与 `VideoProcessorSetOutputColorSpace`（`16–235` BT.601 NV12），`Mp4Recorder` 在输入/输出媒体类型统一声明 `MF_MT_VIDEO_NOMINAL_RANGE`、`MF_MT_YUV_MATRIX`、`MF_MT_VIDEO_PRIMARIES` 与 `MF_MT_TRANSFER_FUNCTION`，避免播放器误判色阶导致发灰发白。
- **提升 MP4 文字清晰度**：
  - CPU `NV12` 缩放（`write_nv12_scaled`）从最近邻跳像素升级为定点双线性插值（`sample_bilinear_bgr`），并将 MP4 默认最大宽度上限从 `1920px` 提升至 `2560px`。
- **减少 MP4 关键帧毛刺与体积**：
  - 移除强制每秒插关键帧的 `MF_LOW_LATENCY`，显式设置 `MF_MT_MAX_KEYFRAME_SPACING` 为 `2s` GOP，并将目标码率调整为 `width * height * fps / 8`（`1–12 Mbps`）。

---

## [v2.2.1] - 2026-12-24

### 修复与优化 (Fixes & Improvements)
- **紧急修复 `v2.2.0` GIF 脏矩形编码花屏/马赛克问题**：
  - `GifRecorder` 改为直接调用 `gif` (`0.14.2`) 底层 `Encoder`，修复此前 `image::codecs::gif::GifEncoder` 丢弃 `left`/`top` 偏移并强制 `DisposalMethod::Background` 导致的画面错位、背景清空与满屏花屏；新增单测验证合成后像素坐标与背景保留。
- **提升 GIF 录屏清晰度**：
  - 将 GIF 最大导出宽度由 `960px` 提升至 `1600px`，缩放算法由 `Triangle` 切换为更锐利的 `CatmullRom`，显著改善高分屏文字清晰度。

---

## [v2.2.0] - 2026-12-21

### 新增功能与性能优化 (Features & Performance)
- **GIF 脏矩形差分编码与录屏体验升级**：
  - `GifRecorder` 新增相邻帧最小变化包围盒裁剪与区域内未变化像素透明化（配合 GIF89a `DisposalMethod::Keep`），并自动合并完全静止的重复帧时长，在保持 `1.0x` 原速的同时显著压缩静止画面 GIF 体积。
  - 录屏悬浮胶囊新增实时编码帧率（EMA 平滑 `fps`）显示、编码路径悬停提示（`GPU NV12` / `CPU NV12` / `脏矩形 GIF`）及 **`3s` 倒计时重录** 按钮。
- **长截图接缝微调与裁底容错**：
  - `ScrollStitcher` 新增 `last_added_rows`、`adjust_last_seam` 与 `trim_tail_rows`；长截图预览顶栏新增 `接缝(Npx): -8 / -2 / +2 / +8 | 裁底16` 快捷微调栏，便于快速修正偶发拼接错位或去除底部漂浮干扰。
- **MP4 D3D11 GPU `BGRA -> NV12` 硬件转换管线**：
  - 新增 `GpuNv12Converter`（基于 `ID3D11VideoDevice` / `ID3D11VideoProcessor`），在 GPU 端完成 `BGRA8 -> NV12` 色彩转换与缩放并仅回读紧凑的 `NV12` 平面（回读带宽降低 62.5%）。
  - `WgcStreamSession` 支持按需动态切换 GPU `NV12` / CPU `BGRA`：无鼠标/波纹/按键叠加时直通 GPU `NV12`，启用叠加或显卡不支持时自动无缝回退至 CPU 定点 `NV12` 路径。

---

## [v2.1.5] - 2026-12-16

### 性能优化 (Performance)
- **大幅提升区域录屏帧率与录制流畅度**：
  - **采集与编码双线程流水线**：将 MP4 / GIF 编码器拆入独立的 `flashpin-rec-enc` 有界通道线程，抓屏与编码并行执行；静止画面且无鼠标/按键叠加时 200 ms 心跳复用，减少重复编码。
  - **Media Foundation 原生 `NV12` 直通**：`Mp4Recorder` 优先以 `MFVideoFormat_NV12` + 低延迟模式（`MF_LOW_LATENCY`、`MF_SINK_WRITER_DISABLE_THROTTLING`）输入 H.264 编码器，配合单次遍历定点 BT.601 转换与缩放行缓存，消除 `RGB32` CPU 色彩转换与整图克隆开销（不支持时自动回退 `RGB32`）。
  - **WGC 零拷贝共享帧与回读节流**：`WgcStreamSession` 通过 `Arc<CapturedImage>` 零拷贝传递最新帧，并对高刷屏回读加入 25 ms 冷却限频，降低 GPU 同步开销。
  - **高精度帧间隔定时器与发布编译优化**：使用 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` 替代易受 15.6 ms 时钟粒度影响的普通休眠，并在 `release-dist` 中为 `capture` 与 `image` crate 启用 `opt-level = 2`。

---

## [v2.1.4] - 2026-12-15

### 优化与修复 (Improvements & Fixes)
- **彻底修复区域录屏（MP4 / GIF）倍速快进与音画漂移**：
  - 将录屏线程由“理论固定步长累加计时”切换为暂停感知的真实挂钟时间（`ActiveWallClock`）+ 截止时间节拍控制，无论采集与编码实际帧率如何波动，回放速度始终保持严格 `1.0x` 原速。
  - `Mp4Recorder` 通过单帧缓冲按真实相邻帧间隔动态写入 Media Foundation `SetSampleDuration`，并将同尺寸帧改用 `Cow::Borrowed` 零拷贝提升吞吐；启动主循环前清空初始化预缓冲音频并按真实经过微秒同步 AAC 音轨。
  - `GifRecorder` 新增 `push_frame_at` 与 `quantize_delay_ms`，按真实帧间隔写入并累计补偿 GIF89a `10ms` 分辨率取整误差。

---

## [v2.1.3] - 2026-12-14

### 新增功能与优化 (Features & Improvements)
- **新增操作完成桌面提示弹窗开关**：
  - 在 **「设置 → 常规与保存 → 启动与交互」** 新增「截图 / 保存 / 复制完成显示提示弹窗」开关（默认开启，持久化于 `show_capture_toast`）。
  - 关闭后，截图保存/复制、贴图保存/复制、OCR 复制、取色、长截图及录屏保存均改为静默完成，不再在右下角弹出浮窗；保存设置后即时生效，软件更新与空剪贴板提醒仍保持正常提示。

---

## [v2.1.2] - 2026-12-14

### 优化与修复 (Improvements & Fixes)
- **导出文件名与保存目录旧品牌自动迁移**：
  - `AppConfig` 加载配置时自动将从早期 `PixPin-RS` 升级遗留的文件名模板前缀（如 `PixPin_{yyyyMMdd}_{HHmmss}_{w}x{h}`）迁移为 `FlashPin_...`，并将默认保存目录从 `...\pixpin-rs` 自动迁移至 `Pictures\FlashPin` 后持久化写回。

---

## [v2.1.1] - 2026-12-11

### 智能识别精准度与稳定性优化 (Hover Detection & Modal Snapping)
- **大范围多峰 + 全四边闭环视觉弹窗检测**：
  - 将视觉边框探测扫描半径扩大至 `±1200 × ±1000`，在四方向采集最多 6 个最强边缘峰值（不再遇内部灰线即停），对候选框进行四边连续度（`>= 0.72`）、对比度闭环及面积加权评分，并做 `±2px` 边缘精调；即便悬停在大型网页弹窗顶部标题栏、中部表单或底部按钮区，也能精准吸附外层弹窗而非内部碎框。
- **UIA 壳层穿透深化与默认“沉稳结构优先”策略**：
  - 放宽 Chromium/SPA 页面 UIA 深度遍历参数（`MAX_DEPTH = 24`、`MAX_WRAPPER_HOPS = 12`、`MAX_CACHE_CALLS = 40`），过滤文本/滚动条等叶子噪音控件并优先探索语义容器节点。
  - 新增 `choose_default_stack_index`，默认优先吸附 `>= 240×180` 且占窗口合理面积的结构化弹窗/面板或主窗口，不再自动跳选极碎的小控件（仍可通过鼠标滚轮向下钻取细粒度控件、向上扩选整窗/全屏）。
- **悬停防抖与滚轮层级锁定**：
  - 增加 `4px` 悬停防抖死区消除微颤跳变；滚轮切换层级后在 `24px` 位移内锁定当前选区并屏蔽迟到的异步刷新覆盖；截断顶栏过长窗口标题以减少画面遮挡。

---

## [v2.1.0] - 2026-12-11

### 性能与内存深度优化 (Background Memory & Resource Optimization)
- **后台空载内存暴降 >99%**：
  - 改造前后台双进程常驻 **376.9 MB 工作集 / 538.0 MB 私有提交 / 100 线程**；优化后日常托盘空载仅占 **~1.1 MB 工作集 / ~2.9 MB 私有提交 / 6 线程**。
- **`--snip-host` 按需拉起与 90 秒空闲自动退出**：
  - 托盘启动时不再预先驻留隐藏的截图宿主进程，改为首次触发截图/贴图时以 `--snip-host --initial-snip` 按需拉起并在创建窗口前第一时间冻结当前桌面，兼顾首帧瞬态捕获与同进程零闪烁贴图交接；无活动贴图且空闲 90 秒后优雅退出并完整释放 GPU/DX12/字体资源，90 秒内连续截图仍可毫秒级唤醒。
  - 移除 `--snip-host` 启动时无条件的 `warm_wgc_worker()` 空载 D3D11/WinRT 预热，休眠期同步清理 `preconverted_rgba` 缓存并收紧回溯队列上限。
- **共享 OCR 推理池改为“懒加载 + 3 分钟空闲自动卸载”**：
  - `OcrServerGuard` 不再在开机时预先加载 ONNX Runtime 与 PP-OCRv6 模型，改为首次 OCR 请求时按需加载；连续识别保持毫秒级热缓存，空闲 3 分钟后自动卸载 ONNX/DirectML 会话并裁剪工作集；同时将 `inter_threads` 固定为 `1`、收敛 `intra_threads` 上限。
- **全窗口低内存 `wgpu` 配置与工作集回收**：
  - 全量 UI 窗口统一配置 `MemoryHints::MemoryUsage` 与 `PowerPreference::LowPower`，显著削减 DX12 内存池预留，并在托盘空闲、宿主休眠及 OCR 卸载后主动调用 `SetProcessWorkingSetSize` 回收冗余页面。

---

## [v2.0.0] - 2026-12-11

### 重大更新 (Major Features & UI Redesign)
- **全新 Obsidian Glass 品牌视觉与极简浅色界面**：
  - 启用全新 Obsidian Glass 圆角矩形立体玻璃品牌图标，同步替换托盘图标、窗口图标与 EXE 多尺寸内嵌图标资源（打包自动触发 Explorer 图标缓存刷新）。
  - 全面重构设置中心与托盘/贴图原生右键菜单为 macOS / CleanShot X 风格极简浅色体系，搭载 `Segoe UI Variable` + `Noto Sans SC` 3 档无微调中英混排字体。
- **截图工具栏紧凑化重构**：
  - 主工具栏由 26 个扁平控件精简为 **6 个标注分组槽位 + 按需撤销/重做 + 合一外观效果入口**，主胶囊宽度由 ~800px 缩减至 ~526px；二级属性条支持组内子工具切换及上下文智能过滤。
- **跨应用原生拖拽发送（OLE `CF_HDROP`）**：
  - 基于 Windows Shell `IDataObject` 实现原图直接拖出，支持在贴图悬停栏拖手、`Ctrl + 左键拖动` 贴图本体以及历史记录预览图/「拖出发送」按钮直接拖往微信、钉钉、浏览器或桌面文件夹。
- **局部放大镜标注（Loupe）与自定义文字水印**：
  - 新增圆形放大镜标注（支持点选原地放大或拉线引出、`2x / 2.5x / 3x / 4x` 倍率、3 档半径与 3 控点调整）。
  - 新增自定义文字水印（支持斜向平铺 / 右下角 / 左下角 / 居中与 `{date}` / `{time}` / `{datetime}` 动态占位符），支持截图浮层实时预览、贴图右键开关及「设置 → 常规与保存」默认模板持久化。
- **MP4 录屏同步录制系统声音与麦克风**：
  - 基于 Windows 原生 WASAPI Loopback（系统内录）与麦克风实时重采样 48kHz 立体声混音，通过 Media Foundation 编码 AAC 音轨封装到 MP4；悬浮胶囊与「设置 → 区域录屏」均支持「系统音」「麦克风」独立开关（无可用音频设备时平滑回退纯画面）。

---

## [v1.1.1] - 2026-12-11

### 优化与修复 (Improvements & Fixes)
- **增强敏感信息自动打码（国际号码与座机）**：新增 `+86` / `0086` 前缀中国手机号与 `0xxx-xxxxxxxx` 国内座机识别，自动将前导 `+` 号一并纳入打码遮罩范围。
- **新增表单上下文配对打码**：识别到「`证件号码` / `身份证` / `手机` / `邮箱` / `银行卡号` / `密码` / `密钥`」等表单字段标签时，自动关联其正下方、右侧或行内冒号后的真实数值进行打码（精准过滤占位文字并自动去重），轻松覆盖非标准长度测试证件号等场景。
- **修复贴图美化后 OCR 坐标错位问题**：切换或还原「Mockup 美化卡片」改变图片尺寸后，自动同步重置 OCR 与翻译状态缓存，确保后续打码和识字坐标准确无误。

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
