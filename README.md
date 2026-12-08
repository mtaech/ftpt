# Photo Tool

一款基于 **GPUI**（[gpui-kit](https://gpui-kit.com) 0.12.0）的桌面照片管理和筛选（Culling）应用。

![截图](screenshot.png)

## 功能

- **目录扫描** — 打开文件夹自动扫描 JPEG + RAW（单层/递归可配）
- **网格浏览** — 缩略图虚拟网格，堆叠分组（同画面多格式/连拍），RAW 内嵌预览快速加载
- **标记筛选** — 评分（1-5★）、颜色标签、旗标（Pick/Reject），多维筛选 + 排序
- **预览模式** — 全尺寸查看，滚轮缩放，拖拽平移，1:1 全分辨率
- **物种识别** — org_det + bird_det 双检测器融合 → BioCLIP 2 全物种零样本分类 + 可选 BirdTrace-FastViT-MA36-10K 专职鸟类精认 → 名录映射（单张/批量/群鸟多主体校核）
- **文件操作** — 删除（回收站/永久）、移动、复制、批量重命名（可撤销）
- **格式转换** — RAW 内嵌预览→JPEG、缩放导出、调整参数烘焙
- **信息面板** — EXIF 元数据（相机/镜头/拍摄参数）、全局物种统计
- **双主题** — 亮色 / 交易终端风格近黑暗色

## 截图

*(待补充)*

## 构建

### 前置条件

- Rust **nightly** 频道（edition 2024 需要）
- Linux：运行 GPUI 需要 X11/Wayland（无头环境用 `xvfb-run`）；RAW 解码由纯 Rust `flashraw` 静态编译，无需安装 `libraw`
- Windows/Linux：需 ExifTool 运行时（`local-lib/exiftool/`，见 `docs/exiftool-update.md`）

### 命令

```bash
# Rust 全量构建
cargo build

# 前端检查 / 单测（GPUI 版，crates/photo-ui）
cargo check -p photo-ui
cargo test -p photo-ui

# 核心测试
cargo test -p photo-engine -p photo-recognize -p photo-domain -p photo-config

# 开发运行（GPUI 桌面窗口）
cargo run -p photo-ui

# 无头冒烟（无需真实显示器）
XDG_CONFIG_HOME=/tmp/ptlease-config xvfb-run -a cargo run -p photo-ui --example lease_smoke
```

### 发布打包（Linux tar.gz / AppImage）

```bash
# 校验发布资产、版本与打包工具链（不构建不拷贝）
scripts/package.sh --verify-only
scripts/package.sh --verify-only --appimage

# 打包便携 tar.gz（默认）→ dist/ftpt-<version>-linux-x64.tar.gz
scripts/package.sh

# 打包跨发行版 AppImage（zstd 压缩 + 自包含必要运行库 + 图标与 AppStream）
# → dist/ftpt-<version>-x86_64.AppImage
scripts/package.sh --appimage

# 一次构建同时产出 tar.gz 与 AppImage
scripts/package.sh --format all
```

- **可选参数与环境变量**：`--comp zstd|gzip|xz`（默认 `zstd` level 3）、`--appdir-only`（仅组装并自检 `dist/ftpt.AppDir`）、`APPIMAGETOOL=/path/to/appimagetool`、`APPIMAGE_RUNTIME_FILE=/path/to/runtime-x86_64`（离线打包）。
- **应用图标与桌面集成**：默认使用仓库根 `icon.png` 与 `assets/ftpt.svg`。AppImage 首次启动时会自动将多尺寸 PNG 图标（`48/128/256/512`）与 SVG 安装到 `${XDG_DATA_HOME:-~/.local/share}/icons/hicolor/`，并写入 `applications/ftpt.desktop`（`Exec=` 指向真实 `$APPIMAGE` 路径，`Icon=ftpt`，`StartupWMClass=ftpt`，适配 KDE Plasma / GNOME 菜单与任务栏）；设置 `PHOTO_SKIP_DESKTOP_ENTRY=1` 可跳过自动集成。
- **只读挂载兼容**：模型（`models/`）、名录库（`data/bird_catalog.db`）、标签向量（`data/taxon/`）与 ExifTool 作为只读资产随包分发；配置（`config.toml`）、日志（`logs/`）、全局物种索引（`global.db`）与导入账本（`import_ledger.db`）统一写入可写用户配置目录（默认 `~/.config/pt/`，遵循 `PHOTO_CONFIG_DIR` / `XDG_CONFIG_HOME`）。

## 技术栈

| 层 | 技术 |
|---|---|
| 前端 | [GPUI](https://gpui.rs/)（经 [gpui-kit](https://gpui-kit.com) 0.12.0；`crates/photo-ui`，Dock 三栏 + Material You 主题） |
| 后端 | Rust（`photo-engine` / `photo-recognize` / `photo-config` / `photo-domain`） |
| RAW 解码 | [flashraw](https://crates.io/crates/flashraw)（纯 Rust + SIMD/多核，零 C++ 依赖） |
| EXIF | exiftool 主后端 + FlashRaw 回退后端 |
| 图片管线 | 进程内解码：缩略图 / 2560 母版 / 1:1 全分辨率（`ImageManager`，无 IPC） |
| 缩略图 | 磁盘缓存 + Lanczos3 缩放 |
| 配置 | TOML + 便携模式优先 |
| 许可 | MIT |

## 许可

本程序：[MIT](LICENSE)。

随发布包分发的模型与生物名录资产来自第三方，各自许可与署名要求见 [NOTICE](NOTICE)
（BioCLIP 2 = MIT；TreeOfLife-200M = CC0-1.0；Catalogue of Life China = CC BY）。
⚠️ `models/org_det.onnx`（YOLOv8s-OIV7）与 `models/bird_det.onnx`（YOLO11s）基于 Ultralytics，为 **AGPL-3.0**（copyleft，与收不收费无关）：
包含该权重的发布包整体按 AGPL-3.0 分发（文本见 [LICENSE-AGPL-3.0.txt](LICENSE-AGPL-3.0.txt)），
本仓库源码仍为 MIT；只是想搬进闭源产品的人需要先换模型或买商业许可。
