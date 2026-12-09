# Repository Guidelines — Photo Tool

## 项目概述

Photo Tool 是一个**照片管理与筛选（culling）**应用，用于浏览、标记、识别和转换照片。Cargo workspace 含 5 个成员：

- `photo-domain` — 纯类型叶子 crate（Capture, ExifMetadata, XmpMetadata, Recognition 类型, 枚举），依赖仅 serde + chrono
- `photo-engine` — 文件操作引擎（scanner, ops, exif, thumbnail, convert, folder_db, batch_ops, global_db 跨文件夹鸟种索引, histogram 直方图/剪切, phash 近重复检测 dHash/聚类, template 命名模板, undo 批量撤销日志, removable 可移动设备检测；RAW 解码基于纯 Rust `flashraw 0.7`），**全同步**
- `photo-recognize` — 物种识别管线（org_det + bird_det 双检测器融合 → **BioCLIP 2 全物种零样本分类 + 可选 BirdTrace 专职鸟类精认** → 名录补充，ONNX Runtime），**全同步**
- `photo-config` — 配置读写（TOML + SQLite 持久化）
- `photo-ui` — **GPUI 桌面前端**（gpui-kit 0.13.0：统一 40px 顶栏 + Dock 三栏 + 网格/预览/幻灯片/鸟种名录 + 居中模态弹窗，双区色彩架构：Obsidian Slate / Archival Herbarium 壳体 + 严格零彩度画布背景 + 默认林苔 `#4e7a5b` 自然强调色，全界面 0.5px 发丝线），2026-09 起是唯一前端（原 Tauri v2 + Vue 3 版 `crates/photo-tauri` 已删除）

核心工作流：**目录扫描（单层/递归可配）→ 浏览/标记/筛选 → 物种识别（单张/批量，BioCLIP 全物种）→ 文件操作（删除/移动/复制/重命名，可撤销）→ 格式转换/导出预设**；另含 **全局物种统计、幻灯片**。历史迁移（Tauri v2 → GPUI 重写）见 git 历史与 `docs/gui-design-manual.md`（GPUI 版设计手册）。

---

## 架构与数据流

```
                    ┌─────────────────────────────────────┐
                    │            photo-domain              │
                    │  Capture, ExifMetadata, XmpMetadata  │
                    │  ImageFormat, 枚举（纯数据，零依赖）   │
                    └──────────┬──────────────────────────┘
                               │
              ┌────────────────┼────────────────┐
              ▼                ▼                ▼
     ┌──────────────┐  ┌──────────────┐  ┌──────────────┐
     │ photo-engine │  │photo-recognize│ │ photo-config │
     │ scanner,ops  │  │ detect,bioclip │ │ TOML+SQLite  │
     │ exif,xmp,    │  │ catalog,     │  │ 便携配置     │
     │ thumbnail,   │  │ pipeline     │  └──────────────┘
     │ convert,     │  └──────────────┘         ▲
     │ folder_db    │         ▲                 │
     └──────────────┘         │        ┌──────────────────────┐
     所有模块全同步            └────────│      photo-ui        │
                            依赖      │  (GPUI 桌面前端 crate) │
                                      │   直接函数调用，无 IPC  │
                                      └──────────────────────┘
```

- `photo-ui` 依赖其余四者（**同进程直接调库，无 IPC、无绑定层**）；`photo-recognize` 依赖 `photo-domain`（RAW 输入解码调用 `photo_engine::thumbnail::decode_raw_preview`）
- **前端**（`crates/photo-ui/src/`）：GPUI 单进程应用——`app.rs` 组装统一顶栏与 Dock 三栏（左：文件树/批量操作；中：网格/预览/幻灯片/鸟种名录；右：信息/调整/校核/保存，默认激活「信息」）、注册键位（含 `Ctrl+F` 检索与 `C` 双图对比）；`actions.rs` 定义 action；`views/` 出视图（原 `activity_bar.rs` 与 `source_bar.rs` 已退场）；`state/`（`AppState` / `engine_ops` 引擎桥）；`model/`（筛选/排序/堆叠/连拍/预览数学/鸟种名录等纯逻辑）；`image/`（`ImageManager` 进程内解码）
- **无跨语言绑定**：Rust 类型不再导出 TS；domain/config/recognize 上的 `specta` **可选 feature** 是 Tauri 版遗留，默认构建不启用

### 核心数据流

1. **scanner** → `Vec<Capture>`：walkdir 单层（`max_depth(1)`）扫描，**每个图片文件一个 Capture**（扫描模型不配对）；网格**显示层**按配置堆叠模式分组（`crates/photo-ui/src/model/stacks.rs`：ByTime 同组照片堆叠按拍摄时间 ≤2s 聚类、ByFileName 同 stem 合并、None 关闭；主格式默认 JPEG 优先，堆叠组底部成员缩略图带点击直达激活格式、语义徽标区分同画面多格式/连拍，方向键在堆叠组间导航、Q/E 组内切换）；扫描期不做任何筛选，识别状态等元数据在扫描后才从 folder_db 读取，全部筛选由 `crates/photo-ui/src/model/filter.rs` 在 CaptureMeta 层面执行。**可移动设备（SD / CF / CFexpress / 读卡器）上默认跳过 RAW**（`ScanOptions::skip_raw`）：判据 `photo-engine::removable::drive_of_path` 在 app 层算好传进来，收集阶段就剔除，后面的 EXIF / 缩略图 / folder_db / 识别全不碰；开关 `AppConfig.skip_raw_on_removable`（默认开，设置 → 文件扫描）
2. **Capture** → **exif**：提取 EXIF（统一走 `ExifProvider` 抽象：**exiftool 主后端**（`-stay_open` 长驻进程 + JSON，覆盖 JPEG/RAW 及厂商私有对焦点），**FlashRaw 回退后端**（RAW 专用，零像素解码读容器头基础 EXIF）；原 `rawlib`/LibRaw 与 kamadak-exif 均已移除）；`CaptureMeta::enrich_with_exif` 回填摘要（类型 `ExifMetadata` 定义在 domain，提取机械在 engine）
3. **Capture** → **ops**：删除（回收站/永久）/移动（跨设备 copy+delete 回退）/复制/批量重命名
4. **SourceFile** → **thumbnail**：磁盘缓存 JPEG 字节（缓存键 = `DefaultHasher(CACHE_VERSION=6 + variant + path + size + file_size)` 的 `{:016x}.jpg`，目录 = 照片目录 `.pt/thumbs`，每文件夹独立）；RAW 解码统一走纯 Rust **`flashraw 0.7`**（`Tone::Standard` 机内曝光/色彩口径 + 相机白平衡 + 精确裁切与旋正）：网格缩略图优先提取内嵌 JPEG，母版走 `Demosaic::HalfSize` 按 `u32::MAX` 键落盘（内嵌 JPEG 长边 ≥2048 时直用省解码），1:1 全尺寸与导出走 `Demosaic::Auto`（Bayer→AHD，X-Trans→EdgeAware）；常规图走 DCT / zune-jpeg 快路径
5. **Capture** → **convert**：RAW 内嵌预览→JPEG、常规图缩放（Lanczos3）；`export_adjusted` 全尺寸烘焙（调整参数渲染）
6. **Capture** → **recognize**：`photo-recognize` 管线（**双模型融合检测**：`org_det.onnx` 通用生物检测 YOLOv8s-OIV7 601 类闭集 153 生物白名单 + `bird_det.onnx` 专职鸟/哺乳高召回 YOLO11s COCO，共享 640×640 等比 LetterBox 张量，见 `docs/adr/0010` → 按需 2×2/3×3 切片检测，含 0 框/纯背景/交叉验证清空自动切片救场、OpenImages `IsGroupOf` 群体框抑制与贴缝半框去重 → **BioCLIP 2 全物种零样本批量分类 + 可选 BirdTrace-FastViT-MA36-10K 专职鸟类分流精认** Top-5 → 交叉验证 + 伴生植被清理 + 名录补充）→ `Recognition` 三态（Confirmed/NeedsReview/Unrecognized）→ `folder_db` upsert 到文件夹级 `.pt/data.db`。**多主体**：主体列表存 `recognition.subjects` JSON 列，顶层字段恒 = 主主体（见 `docs/adr/0011`）：
   - `org_det.onnx`（必需，YOLOv8s-OIV7 `[1,605,8400]`，向下兼容旧版 YOLOE `[1,N,38]`）+ `bird_det.onnx`（可选随包分发，缺失优雅降级）：等比 LetterBox 114 灰边输入；多框选取 = 剔除近满幅、包住主体的生境背景与包住 ≥2 独立个体的 `IsGroupOf` 群体框 + 未贴缝完整框优先去重 + 贴缝半框/严格包含去重；切片触发后上限放宽至 32；全部检测与切片救场仍无框时才**退回整图识别**
   - `bioclip2_model_int8.onnx` 图像塔（全物种主后端，CPU int8）→ 与 `data/taxon/` 的文本 embedding 做余弦检索 → **标签本身就是学名**，名录只补中文名与 `taxon_id`
   - `birdtrace.onnx` + `data/taxon/birdtrace_map.json`（可选专职鸟类外挂，BirdTrace-FastViT-MA36-10K 384×384 FP32 10,480 种，CC BY-NC 4.0，缺失优雅降级全走 BioCLIP 2）：高分无冲突 `"bird"` 框直通 1-pass（以鸟为中心带背景正方形裁剪 + 全国软先验 / 省级硬掩码），低分/冲突鸟框与手动框选/对焦点先经 BioCLIP 2 验证 `Aves` 后再精认，杜绝非鸟误检绕过交叉验证；Windows 下 FP32 可走 DirectML GPU
   - 产出 `TaxonMatch`（taxon_id 可选 + 种属科三级中文名回落）；「分类 + 落到物种」收在 `Classifier` trait 里，管线不关心后端实现
### 模块依赖关系

- `photo-ui` 依赖其余四者；`photo-engine` 依赖 `photo-domain`（单向 DAG，由 crate 边界强制）；`photo-recognize` 依赖 `photo-domain`；`photo-config` 独立；`domain` 是纯叶子

---

## 关键目录

|---|---|
|`crates/photo-domain/src/domain.rs`|纯类型（Capture, ExifMetadata, XmpMetadata, 枚举），零外部 crate 依赖；`specta::Type` derive 经 feature 门控（`cfg_attr(feature = "specta", ...)`）|
|`crates/photo-engine/src/`|文件机械：scanner, ops, exif, thumbnail, convert, folder_db, batch_ops, adjustments, **crop**（无黑边几何/16&8-bit 重采样/BGRA 旋转画布）, phash, removable（全部同步）|
|`crates/photo-engine/src/removable.rs`|可移动设备检测（Linux：`/proc/mounts` 找**最内层**覆盖挂载点 + `/sys/class/block/<dev>/removable` 或 sysfs 的 `usbN`；Windows：`GetDriveTypeW`；其他平台视为固定盘）。`drive_of_path` 是「要不要跳过 RAW」的唯一判据；`set_removable_override` 给无头冒烟/排查强制覆盖。刻意要求挂载点位于 `/run/media`、`/media`、`/mnt` 下——系统盘本身就是 SD 卡时 `/` 也可移动，不加闸门会把所有目录都判成卡上|
|`crates/photo-engine/src/folder_db.rs`|文件夹级 SQLite（`.pt/data.db`）：exif_cache / xmp_meta / recognition / adjustments / keywords / **duplicates**（近重复结果，派生可重算）六表，rusqlite_migration 版本化|
|`crates/photo-recognize/src/`|识别管线：lib.rs(Recognizer 门面+BioCLIP/可选 BirdTrace 装配), classifier(后端 trait + Classified), bioclip(BioCLIP 2 图像塔+余弦检索), birdtrace(可选 BirdTrace-FastViT-MA36-10K 专职鸟类后端), detect(org_det+bird_det 双检测器融合), catalog(名录查询+按学名查), pipeline(双分类器分流+交叉验证)|
|`crates/photo-config/src/lib.rs`|配置读写（TOML + SQLite 持久化）；AppConfig 含 favorite_dirs/recent_directories/theme(默认 Dark)/accentColor(默认 `#4e7a5b` 林苔)/viewingBackground(默认 FollowTheme)/leftPanelWidth(200–480, 默认 200)/rightPanelWidth(240–480, 默认 268)/thumbnailSize/detectionSource/stackMode(默认 None 不堆叠)/exportPresets/exportDir(导出目标目录记忆) 等|
|`crates/photo-ui/src/app.rs`|GPUI 应用装配：窗口、键位表（`PhotoBrowser` 中 `R` = 裁切、`Shift+R` = 主体校核；拆分 `CropOverlay`/`CropOverlayInput`/`SubjectReview`/`ImportGrid` 独立上下文）、action 分发、三栏 Dock 工作区创建|
|`crates/photo-ui/src/views/dock_panels.rs`|gpui-kit Dock 工作区：左右停靠区 + 中央主视图（原 `activity_bar.rs` 与 `source_bar.rs` 已退场并整合入 `header.rs` / `filter_bar.rs`；右栏 4 Tab：信息/调整/校核/保存，默认激活「信息」，`active_right_panel` 联动复位校核焦点）；`DockPanel` 的 `panel_name`/`closable`/`zoomable`/`zoom_control` 语义在这里|
|`crates/photo-ui/src/views/`|header（40px 统一顶栏 + 显示 Popover + 光圈熄灯）/ filter_bar（两行分离：36px 筛选栏 + 34px 独立左对齐动作栏）/ grid（Zone A 校准画布 + `fit_thumbnail` + 裁切缩略图与角标 + 堆叠台阶与成员切换带）/ preview（纯净画布 + 裁切映射语义检测框/AF 准星 + 1:1 导航小图 + `C` 双图对比）/ crop_overlay（LR 级全舞台裁切遮罩、8 套构图参考线与 12×12 旋转细网格、8 手柄与拉直尺）/ slideshow / stats（鸟种名录 Species Atlas：内联 KPI + 按科折叠 + 斜体学名 + 12 月观测节律 + 标本墙）/ filmstrip / histogram（64px 直方图 + 溢出胶囊背板）/ left_panel（200px 单行设备卡）/ status_bar（24px 三段零中点）/ title_bar / context_menu / scroll_area / right_panel/（`components.rs` 共享 0.5px 原语、`rp_shell` 与富多选横幅，以及 `info.rs` [含可编辑关键词与高对比 `btn-toggle-bbox`] / `adjustments.rs` [含独立裁切与拉直区块] / `subject_review.rs` [自动聚焦待复核主体] / `copy.rs` 四面板）/ dialogs/（8 个居中 0.5px 模态弹窗，含 `import_dialog.rs` 与 `settings.rs`）|
|`crates/photo-ui/src/state/`|`AppState`（单实体）/ `engine_ops`（调同步引擎的唯一桥，含 `batch::set_keywords` 与 `recognize::select_stats_species`）|
|`crates/photo-ui/src/model/`|adjust / crop（参考线/预设/舞台布局/命中检测/黄金螺旋） / atlas（鸟种分类解析、按科分组、12 月观测节律）/ duplicates / ebird / export / filter（含 `search_query`）/ sort / stacks / burst / preview_math（含 1:1 导航小图几何）/ best_frame / filmstrip / subject_review 等纯逻辑 + 内联单测|
|`crates/photo-ui/src/theme/`|双区色彩架构：`material.rs`（HCT/CAM16）+ `scheme.rs`（4 套命名预设：林苔 `#4e7a5b` 默认 / 翠羽 `#2e7d8b` / 暖岩 `#b87d3b` / 极简墨白 `#111111` + 自定义 hex）+ `mod.rs`（Zone B Obsidian Slate Dark / Archival Herbarium Light 壳体、Zone A 严格零彩度 5 档校准画布 `viewing_canvas_style` / `viewing_canvas_style_for`、`semantic_colors` 语义色表、`BORDER_WIDTH = 0.5px` 与关灯模式三态 `LightsOutMode` + 纯黑幕布 `lights_out_overlay` / `lights_out_chrome` / `lights_out_floating`）|
|`docs/todo.md`|**待办总账**（P0–P3，每条带可核实证据与估工）+ 建议顺序与维护约定；与 `docs/open-questions.md`（需拍板项）配套|
|`docs/exiftool-update.md`|ExifTool 本地运行时更新指引（EXIF 后端依赖，进 git）|
|`local-lib/`|`exiftool/`（ExifTool 跨平台运行时：`windows/` perl.exe+exiftool.pl、`linux/` 源码包、VERSION.txt；更新指引 `docs/exiftool-update.md`，不纳入版本控制；原 `libraw.so` 已随 FlashRaw 迁移移除）|

---

## 开发命令

|操作|命令|
|---|---|
|Rust 全量构建|`cargo build`|
|前端检查|`cargo check -p photo-ui`|
|运行核心测试|`cargo test -p photo-engine -p photo-recognize -p photo-domain -p photo-config`|
|前端单测|`cargo test -p photo-ui`（`src/model/` 纯逻辑 + `theme/` 色彩用例）|
|开发运行（GPUI 桌面窗口）|`cargo run -p photo-ui`|
|无头冒烟|`XDG_CONFIG_HOME=/tmp/ptlease-config xvfb-run -a cargo run -p photo-ui --example lease_smoke`（另有 `crop_smoke`、`preview_full_smoke`、`clipboard_smoke`、`adjust_smoke`、`grid_scroll_smoke`、`filter_bar_smoke`、`export_smoke`、`duplicates_smoke`、`batch_ops_smoke`、`context_menu_smoke`、`a11y_smoke`、`recognize_smoke`、`region_smoke`、`rescan_smoke`、`folder_picker_smoke`、`stats_smoke`、`filmstrip_virtual_smoke`、`culling_smoke`、`viewing_smoke`、`right_panel_smoke`、`master_bench`）|
|EXIF 提取验证|`cargo run -p photo-engine --example focus_check -- <图片>`（打印 ExifMetadata + 对焦点；exiftool 不可用或残留进程时先 `taskkill //F //IM perl.exe`）|

---

## 代码规范与常见模式

### 模块组织

- `photo-domain/src/lib.rs` 声明 `pub mod domain` + `pub use domain::*`（re-export 让消费者直接 `photo_domain::Capture`）
- `photo-engine/src/lib.rs` 声明 `pub mod`（scanner, ops, exif, thumbnail, convert, folder_db, batch_ops, adjustments, phash）；XMP 读写实现在 folder_db 的 xmp_meta 表，无独立 xmp.rs
- `photo-config/src/lib.rs` 即库根——config 模块就是 lib.rs 本身
- `photo-ui`：`main.rs` 起 GPUI 应用（`logging::init` → `AppState` → 开窗）；`app.rs` 注册键位与 action，`views/` 组装界面，`state/engine_ops.rs` 是调同步引擎的唯一桥
- 消费者写全路径：`photo_engine::scanner::scan_directory`

### 错误处理

- 每模块一个 `thiserror::Error` 枚举（`ConfigError`/`ScanError`/`OpError`/`ThumbnailError`/`ExifError`/`XmpError`/`ConvertError`/`FolderDbError`/`RecognizeError`），均以 `Io(#[from] std::io::Error)` 起步；外部错误多数 `#[from]`，flashraw/exiftool 错误转成 `String` 变体
- 批量操作返回 `Vec<(PathBuf, Result<(), Error>)>`，逐文件报告
- UI 层不跨边界返回 `Result`；引擎错误在 `state/engine_ops.rs` 落日志并转成状态栏/弹窗提示（GPUI 无 IPC 边界）

### 序列化

- 跨边界结构体统一 `#[derive(Serialize, Deserialize)]` + `#[serde(rename_all = "camelCase")]`；纯枚举（`Rating`/`ColorLabel`/`Flag`/`Theme` 等）不加 rename
- `#[cfg_attr(feature = "specta", derive(specta::Type))]` 门控保留在 domain/config/recognize（Tauri 版导出 TS 绑定用）；默认构建不启用，也没有消费方

### 同步 vs 异步

- **core 层全同步**（grep 无 async/await/tokio 命中）；`photo-ui` 在 GPUI executor（`cx.spawn` / 后台线程）里跑同步引擎调用，靠 `AppState` 的 loading/进度字段驱动重绘

### 命名惯例

- 模块/函数 snake_case，类型/枚举 PascalCase，测试统一 `test_<subject>_<scenario>`
- 谓词 `is_*`；动词前缀 `get_or_*`/`extract_*`/`set_*`
- 错误类型 `ModuleNameError`；注释全部为中文
- 前端就是 Rust（GPUI），沿用同一套命名；没有 TS 层

### 已知陷阱

- **gpui 的 `img` 会把框撑成原图比例，方形容器直接裁掉一部分**（2026-10-15 导入缩略图「宽扁/被裁」）：
  `img()` 在 `request_layout` 里按图片内在比例设 `aspect_ratio`，于是给定额宽度后**高度会被
  按比例顶出去**——横图撑宽（373×280 的框变成 498×373）、竖图撑高（373×373 的框变成 373×497），
  外层 `overflow_hidden` 再把它裁掉一部分（`size_full()` / `.size()` / `.max_h()` / 绝对定位都拦不住，
  实测四种写法都是 497）。**正解是自己算「按比例适配」的框**：生成缩略图时顺手读一下 JPEG 头的
  像素尺寸（`image::ImageReader::with_guessed_format().into_dimensions()`，不解码像素），渲染时
  `fit_thumbnail(edge, size)` 算出 `w/h`（两边都比 `edge` 小或等于，且至少一边相等），
  再用 `.w(px(fit_w)).h(px(fit_h))` 给死——框比例与原图一致就不会被 taffy 改写，剩下的留白由
  容器的 `items_center/justify_center` 居中。回归网：`import_smoke` 断言 2/3/5 列下每个
  「图片层 ≤ 预览区且至少一边填满」，并把素材改成横图/竖图/宽幅三种比例加满画幅黄框，便于像素目检。

- **Linux「复制图片」别再用 arboard 的 `set_image`**（2026-09-25）：它的公开 API 只有 `set_image`
  （RGBA → **同步 PNG 编码**）、`set_file_list`、文本 / HTML，没有「按任意 MIME 塞原始字节」的入口；
  39MP 照片就是秒级 CPU + 几百 MB 内存，而且（第一版实现）这一步曾在**主线程**做——直接冻住 UI
  （实测 3000×2000 噪声图 3867ms）。现在统一走 `state/clipboard_file.rs`：Wayland 用
  `wl-clipboard-rs::copy::copy_multi`（多 MIME、库内部线程服务、**不 fork**），X11 用 `x11rb` 自写
  selection 服务器（`x11-clipboard` 只支持单目标、arboard 不暴露它的 `write`）。只有回退路径
  （RAW / 平台不支持）才用 arboard，且必须在**后台线程**调用。诊断开关 `PHOTO_CLIPBOARD_LEGACY_PNG=1`。
- **cargo 默认吃满全部核心，会打断前台工作**（2026-09-24）：`.cargo/config.toml` 里加了
  `[build] jobs = 8`（16 核留一半给前台）与 `rustc-wrapper = "scripts/nice-rustc.sh"`——
  包装脚本把 rustc **及其派生的链接器**降到 `nice -n 19` / `ionice -c 2 -n 7`（best-effort 最低档），
  前台一旦要 CPU/磁盘就优先拿到；缺 nice/ionice 时脚本降级为直接 exec，不会让构建失败。
  验证手法：`cargo check -v` 的输出里应出现 `scripts/nice-rustc.sh <rustc> …`；
  想全速构建时 `cargo build -j 16`。**别把 `jobs` 调回默认**——用户明确要求「编译时别卡我」。
- **dev 构建必须给密集计算的 crate 开 `opt-level = 3`**：根 `Cargo.toml` 的 `[profile.dev.package.*]` 需覆盖 `image`/`flashraw`/`flashraw-core`/`flashraw-codecs`/`flashraw-formats`/`moxcms`/`rusqlite`/`photo-engine`/`jpeg-decoder`/`zune-jpeg`/`zune-core`，**以及 `matrixmultiply`/`photo-recognize`**。两处实测：① 生成 39MP JPEG 的 2560 预览母版 **debug 7.45s vs release 0.55s**（漏开就是「点开一张图卡 7 秒」）；② 单张识别 **debug 2123ms vs release 294ms**——元凶是 `matrixmultiply`（BioCLIP 余弦检索的 sgemm 内核，名录子集 93,452 类 × 768 维），漏开就是「识别一张等 2 秒」，加上两个 crate 后降到 504ms。**排查手法**：`perf` 在本环境不可用，用 `gdb -batch -p <pid> -ex 'thread apply all bt'` 连续 attach 采样、按 crate 聚合帧数即可定位（别只靠一两次 A/B 就下「瓶颈在别的运行时」的结论）
- ~~`quick-xml` 在根 `Cargo.toml` 的 `[workspace.dependencies]` 中声明但各 crate src 无引用~~（2026-09-22 核实：根 `Cargo.toml` 里**没有**这条声明；`Cargo.lock` 的 `quick-xml 0.41` 只是 `wayland-scanner`/`xcb` 的传递依赖）
- **exiftool `-stay_open` 长驻进程不能加 `-q`**：`-q` 同时抑制 `{ready}` 标记，导致 execute 读不到结果边界挂起
- **Windows 官方 exiftool(-k).exe 内嵌 `-k`（每命令后等 ENTER）**：程序化调用必须用 `perl.exe exiftool.pl`（photo-engine 已自动处理）；开发时残留 perl.exe 进程会让后续 cargo 命令假死，`taskkill //F //IM perl.exe` 清理（cfg(test) 已跳过真实 spawn；正常退出由 `photo-ui` 的 `main` 调 `shutdown_provider`，仅手动 example 需注意）
- **exiftool 定位优先级**：`PHOTO_EXIFTOOL` env → exe 同级 `exiftool/`（打包）→ 仓库 `local-lib/exiftool/`（开发）→ PATH；升级版本见 `docs/exiftool-update.md`
- **配置目录定位（`photo_config::config_dir()`）**：`PHOTO_CONFIG_DIR`（值就是目录本身）→ `XDG_CONFIG_HOME`（取 `pt/` 子目录）→ `~/.config/pt`；空串按未设置。刻意不用 `dirs::config_dir()`（它在 Windows 给 `%APPDATA%`，会破坏全平台同一相对布局）。`config.toml` 与 `logs/` 都在这个目录下（`logging::init` 从 `determine_config_path()` 的父目录派生）。**无头冒烟的 `XDG_CONFIG_HOME=...` 隔离靠这条生效**：2026-09-19 之前这里硬编码 home，冒烟其实一直读写用户真实配置，`lease_smoke` 的「左停靠区宽度来自配置」检查因此在左栏被拖宽过的机器上假失败。
- **arboard 剪贴板必须留常驻持有者（X11）**：X11 剪贴板的数据是进程应答 X 请求时才提供的，`arboard::Clipboard` 一 drop，选择所有权就没了——「复制图片到剪贴板」会静默变成什么都没复制。`engine_ops` 用 `CLIPBOARD_OWNER` 静态把实例持有到进程退出（Wayland 的 data-control 由合成器接管，不受影响）。`clipboard_smoke` 长期没抓到这条：它以前跑在用户的 Wayland 会话上（窗口根本没落到 Xvfb），读回的是合成器接管的那份数据。
- **无头冒烟必须钉住 X11 后端**：GPUI 选后端只看环境变量（`platform::guess_compositor()`）：`WAYLAND_DISPLAY` 非空 → Wayland，其次 `DISPLAY` → X11。而 `xvfb-run` 只准备 X 显示：在 Wayland 会话里跑冒烟时窗口会落到**用户真实桌面**，帧由真实合成器决定（被遮挡/最小化时不产帧），于是**渲染驱动的行为根本没被测**——渲染驱动的检查（如「对比窗格加载母版」）就因此同一份代码一会儿 13/13 一会儿 12/13（母版加载只在视图真的渲染时才发起；`compare_smoke` 当年就是这样抓出来的，该视图已移除）。所以 17 个 GPUI 冒烟都在 `gpui_kit::application()` 之前调 `photo_ui::app::prepare_headless_smoke()`（把 `WAYLAND_DISPLAY` 置空，GPUI 判空即视为未设置）；要真机 Wayland 目检时设 `PHOTO_SMOKE_ALLOW_WAYLAND=1`。
- **模型/名录库/全局索引库定位（`data_root()`，lib.rs）**：`PHOTO_DATA_DIR` env → exe 同级 `models/`+`data/`（打包便携）→ 仓库根（开发回退，从 CARGO_MANIFEST_DIR/cwd 向上找同时含 `models/` 与 `data/bird_catalog.db` 的目录）；`cargo run -p photo-ui` 下模型在仓库根，否则会报「检测模型文件不存在: <target>/debug/models/org_det.onnx」
- **识别资产（随包分发，均不入 git）**：`models/org_det.onnx`（通用主体检测）+ `models/bioclip2_model_int8.onnx` + `data/bird_catalog.db`（已瘦身为 `animal_info(id, latin_name, cn_name)` 三列，2026-09-22）+ `data/taxon/`（名录子集包：`txt_emb_bioclip-2.{npy,json}` + `zh_names.json` + `VERSION`，**93,484 类**）+ `data/taxon/bird_regions.json`（**可选**：1356 个鸟种的省级分布，`AppConfig.recognition_region` 的地区过滤用；缺失时过滤关闭、识别不受影响）。BioCLIP 的资产目录固定在**名录库同级**的 `taxon/`（即 `data_root()/data/taxon/`）。包 = CoL China 中国名录（硬地理先验）+ **家养/外来补充名单**（30 个学名，2026-09-23 起）+ **3 个文本塔另算列**（马铃薯/葡萄/侧柏——名字在标签空间里但列落在全零填充区）。工具与名单都在 `bioclip_demo/data/`：`build_taxon_pack.py --extra domestic_exotic.txt --computed <dir>`、`compute_text_embedding.py`（文本塔，配方与上游 `make_txt_embedding.py` 逐字一致）。**没有独立的家犬/家猪类**：上游把犬/猪压在 `Canis lupus`（俗名 Domestic Dog）/`Sus scrofa`（俗名 Pig）这同一列里，只能改中文名口径（家犬（狼）/家猪（野猪）），理由与实测见 `docs/todo.md` #7。缺哪个就在 `Recognizer::new` 报对应的 `ModelLoad`，状态栏透传。`bird_model.onnx`（26MB）/ `eye.onnx`（19MB）/ `detect.onnx`（19MB）已删除（备份 /tmp/pt-asset-backup/）；`data/global.db` 是派生索引，删除后重扫自动重建
- 使用了 let-chains（edition 2024 特性），如 `photo-config/config.rs` 便携路径判断
- **评分/旗标/色标筛选在 UI 侧执行**（`crates/photo-ui/src/model/filter.rs`）；`FilterCriteria::has_active_filter` 语义 = 批量操作安全边界（无筛选时禁用）
- **窗口根视图必须是 gpui-component 的 `Root`**：`Button::tooltip` 最终调 `Root::tooltip_overlay(window, cx)`，而它靠 `window.root::<Root>()` 查找——根视图不是 `Root`（例如直接把 `AppState` 当根视图）时**所有 tooltip 被静默丢弃**，表现就是「图标按钮悬停没有提示」（曾把整个 app 的 tooltip 都吃掉：侧边栏 5 个图标、Dock 折叠按钮、预览工具条）。`main.rs` 已用 `Root::new(app_state, window, cx).bordered(false)` 包一层（系统装饰窗口不要再叠自绘边框），无头冒烟 `clipboard_smoke` 会断言根视图是 `Root`。另注意 gpui 的 `InteractiveElement::disabled` 会屏蔽 hover，**disabled 按钮不显示 tooltip**（如未选中照片时的「识别」）
- **Linux 上目录选择对话框别用 rfd 的 XDG portal 后端**（2026-09-25）：rfd 0.14 在 Linux 默认走 portal
  （ashpd + zbus），而它在 GPUI 的 executor 上 `AsyncFileDialog::pick_folder()` **永远不返回、也不报错**
  ——portal 收不到请求（journal 里没有 `parent_window`），rfd 自带的 zenity 兜底又只在 portal **报错**时
  才走。表现就是「打开目录点了没反应、日志干净」。目录选择统一走 `state/folder_picker.rs`
  （KDE → kdialog，其余 → zenity，两个都没有才退回 rfd），回归网 `folder_picker_smoke`。
- **GPUI 鼠标事件给的是「窗口坐标」，不是元素坐标**：`MouseDownEvent` / `MouseUpEvent` /
  `MouseMoveEvent` 的 `position`，gpui 原文是 “The position of the mouse on the window”；
  而 `div().absolute().top(...).left(...)` 画的叠加层是**父元素坐标**——两者直接混用，叠加层会
  整体偏移一个「元素在窗口里的位置」（预览框选曾因此偏出侧栏 + 顶栏约 313,80，用户报「鼠标位置
  和框的位置不在一个地方」）。**正解是锚在同一个元素上**：给画叠加层的那个 div 挂 `on_prepaint`，
  存下它的 `bounds`（`(x, y, w, h)`，窗口坐标），按 `(鼠标窗口坐标 - bounds.origin) / bounds.size`
  归一化——布局怎么嵌套/滚动/平移都不用管。**别用**「视口原点 + 图片偏移」两层相减去凑：能凑对，
  但多一个会写错的假设（第一版就这么修的）。相对量（拖拽平移的 dx/dy）不受影响，只有绝对定位需要换算。
- **GPUI 的点击在 bubble 阶段逐层向上派发，子元素挡不住父行**（2026-09-25）：hit-test 只决定
  **从哪个元素开始**派发，不决定到哪为止——一个带 `on_click` 的 `div` 里再套一个带 `on_click` 的
  `div`，**两个都会收到点击**（gpui-pre 的 `dispatch_mouse_event` 在 bubble 阶段对 listener `rev()`
  遍历，直到 `cx.propagate_event` 变 false）。所以「行尾按钮做成子元素就不会触发整行」是**错的**
  （用户报「最近打开点击删除直接切换到这个目录了」：点 × 把父行「打开这个目录」也跑了）。
  子元素的 handler 里必须 **`cx.stop_propagation()`**（gpui-component 的 `Button` 内部自己会调，
  手写 `div` 不会）。回归网：`folder_picker_smoke` 用**真实鼠标事件**（`TestWindowExt::click`，
  move + down/up + bubble，与手点同一条路径）点星标 / ×，断言只做那件事、不切目录不起扫描。
- **examples/tests 会带上 dev-dependencies 的特性，于是 gpui 的 leak-detection 是开的**（2026-09-24）：
  `crates/photo-ui/Cargo.toml` 的 `[dev-dependencies]` 为了读 a11y 语义给 `gpui-kit` 开了 `test-support`，
  而它会把 gpui 的 `leak-detection` 一并打开。于是**冒烟必须在断言完成后 `std::process::exit(0)`**：
  冒烟的 detached 任务里握着 `task_state`（`Entity<AppState>`），让 App 正常析构就会被
  `entity_map.rs` 的断言判成「Exited with leaked handles」并以 101 退出（检查全过、退出码却是失败，
  很有迷惑性）。`lease_smoke` / `clipboard_smoke` 就是这么被漏掉的（它们只 `cx.quit()` 就返回）。
  **这是冒烟自身的产物，不是产品泄漏**（正常构建不开 leak-detection，真实退出路径不受影响）。
- **GPUI 的溢出滚动容器只滚不画，且内容必须防压缩**：`overflow_y_scroll()` 不产生滚动条——要把容器 `track_scroll` 到跨帧持有的 `ScrollHandle` 上，再把 `Scrollbar` 当兄弟节点叠在 relative 容器里（规格统一在 `views/scroll_area.rs`）。**更坑的是第二个条件**：滚动容器里的内容若是 flex 子项，会被压缩到容器高（横向会被拉伸到容器宽）→ `max_offset = 0`，表现是「滚动条有、thumb 满格、滚不动」。所以纵向内容要 `flex_shrink_0`、横向内容要显式给宽度（胶片条 = n × 96 + (n−1) × 6 + padding）。`stats_smoke` 会断言两处列表的 `max_offset > 0`，这条就是它的回归网。

---

## 测试与 QA

- Rust：`#[test]` 分布在 5 个 crate 的源文件内联 `#[cfg(test)] mod tests`（domain 39 / config 22 / engine 191 / recognize 35 / photo-ui 134），另有 1 个 `#[ignore]` 真机冒烟
- 发布包校验（跨平台，不需要 Windows）：`pwsh scripts/package.ps1 -VerifyOnly`——只做「必需资产 + `data/taxon/VERSION` 字段」校验并打印将要打进去的清单，不构建/不拷贝/不打包。Linux 上没装 pwsh 时可下便携版（GitHub 直连不通就用镜像，如 `https://ghfast.top/https://github.com/PowerShell/PowerShell/releases/download/v7.6.6/powershell-7.6.6-linux-x64.tar.gz`，解压即用）
- 真机识别冒烟：`cargo test -p photo-recognize -- --ignored`（需 worktree/发布根有 `models/` 与 `data/bird_catalog.db`）；单文件手动识别工具：`cargo run -p photo-recognize --example recognize_file -- <图片路径> [models_dir] [catalog_db]`
- 无头冒烟：`lease_smoke` 9 项 / `preview_full_smoke` 5 项 / `clipboard_smoke`（派发 CopyImage 动作 → 小 PNG 走原字节路径 → arboard 读回 64×48；大 JPEG 断言 `TARGETS` 含 `image/jpeg` + `text/uri-list`、**`image/jpeg` 与源文件逐字节相同**、uri-list 正确；再强制回退 PNG 路径断言 arboard 读回 3000×2000；**两条路径期间 UI 最大停顿 < 400ms**（「复制图片卡死」的回归网））/ `adjust_smoke` 16 项（自建 1200×800 JPEG：预览装载参数 / 三条滑杆实体 / 面板可渲染 / 滑杆 Change 事件量化 0.37→0.35 / +1 EV 后预览更亮 149.0→202.9 / 350ms 去抖落库 / 原文件字节不变 / 重置回原图并复位）/ `grid_scroll_smoke` 4 项（自建 48 张 JPEG：网格滚动句柄拿到真实视口 / 内容高于视口 / 写句柄偏移跨帧保留；另支持 `PHOTO_SMOKE_HOLD_MS` 保持窗口供 Xvfb 外部截图目检、`PHOTO_SMOKE_HIDE_PANELS=1` 收起左右侧栏、`PHOTO_SMOKE_COLS=N` 指定列数、`PHOTO_SMOKE_WINDOW=WxH` 指定窗口尺寸、`PHOTO_SMOKE_HOLD_STILL=1` 保持画面静止（注入鼠标做交互验证时要逐像素对比，默认会轻推偏移让滚动条 thumb 停在可见态），并打印 `[diag] 窗口宽/列数/实测容器/列表视口宽`）/ `filter_bar_smoke` **17 项**（筛选栏四个下拉；不需素材：排序/列数两个下拉的创建与选中一致 / emit `SelectEvent::Confirm` 走真实订阅改状态 / 列数写回配置 / 设置页改列数后下拉同步；**镜头 / 物种多选（#13.3）**：注入 3 张 items 后**渲染期自动同步候选**（defer_in）/ 单值 Change 生效 2/3 张 / 与物种取交集 1/3 / 多值 = 命中任一即保留（2 值 → 3 张）/ 清空归位 / 计入 `has_active_filters`）/ `export_smoke` 27 项（**不需模型**：顶栏 / Ctrl+E 的 action 真的打开弹窗 / 输入框文本→草稿 / 已选口径只导出 1 张 vs 取消选择导出筛选结果全部 5 张 / `{seq}` 补零渲染 / 同 stem 不同扩展自动 `_1` 去重 / 长边 600 真的生效 / 质量 95 体积大于 85 / 原文件字节不变 / 目标目录写回配置 / 目标目录不可创建时给真实错误 / **eBird CSV（#9）**：造识别记录 → 门控放行 → 落盘 + BOM 表头 + 物种聚合行；配置目录由冒烟自己钉 `PHOTO_CONFIG_DIR` 隔离）/ `recognize_smoke` 6 项（需 models/：扫描素材 / 识别途中能观察到中间进度 / 跑完 done==total 且每张有状态 / 取消 5s 内生效 / **识别地区装配后启用**）/ `region_smoke` **19 项**（需 models/：扫描素材 / 框选模式开关 / **识别器懒装配与常驻**（冷装配→热复用两段计时）/ 首次框选建结论 / 二次框选**追加**为主体 / `folder_db` 持久化同步 / 全局索引落行 / 批量识别复用同一实例 / **回归**：旧 Unrecognized 记录框选后内存摘要显示物种 + 落库顶层同步为 subjects[0] + 存量坏数据（顶层 NULL + subjects 有结论）重扫后仍显示 + 清临时行）/ `folder_picker_smoke` **16 项**（**不需模型、不弹真框**：PATH 前置假的 kdialog/zenity —— KDE 优先 kdialog / kdialog 失败回退 zenity / 取消返回 None 不报错 / **端到端：派发 OpenDirectory 后真的扫描了假选择器返回的目录**（「打开目录失效」的回归网）/ 写进运行时最近列表 / 同步进 AppConfig / **重读配置文件仍在**（「最近打开 / 上次目录」落盘的回归网）/ 星标加入收藏 / 再点取消收藏 / × 移除最近（运行时 + 配置 + 磁盘）/ 移除最近不影响收藏 / **真实鼠标点星标 / × 只做那一件事、不切目录不起扫描**（2026-09-25 用户报「最近打开点击删除直接切换到这个目录了」的回归网：`TestWindowExt::click` 走 hit-test + down/up + bubble，与手点同一条路径））/ `rescan_smoke` **22 项**（重扫与视图扫描模式：默认单层 / **递归视图被记录**（配置仍是单层）/ F5 保持视图模式 / **删除后重扫仍保持递归**——用户报「多选删除完成后所有图片都不显示了」，bug 重现时列表是 `[]` / 删除后的重扫不把模式降级 / Ctrl+Z 后仍递归 / 按新值重扫回单层 / 失踪文件剔除 + 预览槽位清理 / **打开顶层无照片的目录自动包含子目录**——用户报「点击最近打开后是空的」，红跑是 `[]`，且 F5 之后不再变空 / **可移动设备（SD / CFexpress）上默认跳过 RAW**（2026-10-10）——卡上只留 JPG、状态栏说明原因、F5 仍跳过，撤销设备判据后 RAW 立刻回来且标记复位；红跑把 `skip_raw` 强制 false → **4 项精确失败**）/ `stats_smoke` **16 项**（**不需模型**：扫描+缩略图管线 / 全局索引写行 / 选中物种取记录 / 缩略图按各自目录解析 / 统计视图渲染 / 点击跳转选中 / **滚动条（#4/#3）**：物种榜 max_offset > 0 / 照片网格 1531 / 偏移跨帧保留 / 胶片条横向 862 / **切图后胶片条定位**（选最后一张 → 偏移 -862，当前项进可视区；没换图时不再变动）/ 清临时行）/ `duplicates_smoke` **25 项**（**不需模型**、自建位模式素材：入口开窗 / 作用域 8 张 / 2 组各 2 张 / 无关照片不误报 / keeper = 路径首张 / 落库阈值 + keeper + 时间 / 标 Rejected 不动文件且同步 xmp / 重开弹窗读回落库结果 / 同 stem 多格式被排除 / **空文件健壮性**（0 字节文件进扫描结果但不卡管线、收尾汇总一次、检测仍能收尾）/ 渲染多帧不 panic；支持 `PHOTO_SMOKE_HOLD_MS` 保持窗口截图目检）/ `batch_ops_smoke` **25 项**（**不需模型**、自建 4 张 JPEG：无筛选时批量操作默认锁住 / 「显式确认」解锁 / 筛选一变自动收回 / Delete 键只弹确认不动文件 / 确认后进回收站且记撤销日志 / **Ctrl+Z 真从回收站恢复** / 批量移动落地 4 个文件并撤销回原位 / 批量复制落地 4 个副本并撤销删副本 / 批量重命名生效并撤销改回 / 空模板被拒有提示 / 确认框与重命名弹窗渲染多帧不 panic；支持 `PHOTO_SMOKE_HOLD_MS`）/ `context_menu_smoke` **31 项**（**不需模型**、自建 3 张 JPEG：右键打开菜单 / 10 项 / 目标正确 / **10 项超过 240px 最大高真的产生滚动范围**（max_offset 50px）/ 上下移动跳过置灰项且到边界不环绕 / 预览态首项置灰 / Esc 关闭 / Pick 写进摘要 / 切预览 / 移至回收站只弹确认框且文件未动 / 目标失效诚实报错不误伤别的照片 / 渲染多帧不 panic / **批量选中 3 张后右键（2026-09-25 回归）**：菜单作用域 = 3、文案说「识别选中的 3 张」「标识为 Pick（3 张）」、Pick 写进整批 3 张、多选不被塌成单选、回收站确认框口径 = 3 张、确认后 3 张一起进回收站、Ctrl+Z 一起恢复）/ `a11y_smoke` **21 项**（**不需模型**、自建 3 张 JPEG：网格容器 role=Grid + 名称报「N 张 / M 列 / 已选 K 张」/ 行 role=Row / 格子 role=GridCell + 名称随状态（选中·N 星·Pick）实时更新 + selected 迁移 / 胶片条 role=List + 项 role=ListItem / 右键菜单 role=Menu + 项 role=MenuItem + 置灰项名称带「（不可用）」+ 键盘高亮项报 selected）/ `master_bench` 计时；17 个 GPUI 冒烟都先调 `app::prepare_headless_smoke()` 把后端钉在 Xvfb 的 X11 上（否则 Wayland 会话下窗口落到真实桌面、渲染帧不可控），`xvfb-run` 下无需真实显示器（见开发命令）

### 测试分布

|模块|测试数|覆盖内容|
|---|---|---|
|`photo-domain::domain.rs`|38|扩展名解析、RAW 白名单、enrich_with_xmp/recognition、ExifMetadata 摘要、XmpMetadata 枚举转换、BBox/RecognitionStatus/RecognitionFilter 序列化与状态映射、SortBy 序列化、GPS DMS 转换|
|`photo-config::lib.rs`|22|默认值、TOML 保存/加载往返、配置路径、AppConfig 字段钳制（含 include_subdirectories、export_presets、export_dir 记忆、recognition_region）|
|`photo-engine`|190 + 1 ignore|scanner 单层/递归、ops 移动/复制/重命名/删除（含 sidecar）、识别行同步、thumbnail 缓存键 + **空文件早判**、exif 摘要、convert、folder_db 建表/迁移/upsert/rename 同步/多表清理、adjustments、global_db 索引、histogram 直方图/剪切、**phash dHash/汉明距离/聚类/取消语义与 duplicates 表读写**、template 占位符渲染、undo 三类逆操作、keywords 表|
|`photo-recognize`|35 + 1 ignore|阶段→状态映射、输入源解析（JPEG/RAW）、org_det 输出解码（布局/近满幅让位/越界夹紧）、BioCLIP 后端（npy 解析/species_of/中文名三级回落/top-k 检索/**地区过滤子矩阵裁剪**）、按学名查名录、进度回调|
|`photo-ui`|134|筛选/排序/堆叠/连拍/预览数学/调整参数（量化、chip 文案、相对路径、字段操作）/导出草稿（钳制、预设套用、**预设新建/删除**、目标集口径、输出名去重）/eBird 门控纯逻辑/**近重复检测纯逻辑**（作用域剔除同 stem 多格式、keeper 分组、相对/完整路径互转，`src/model/`）、Material You 色彩（`theme/`）、剪贴板解码、全局索引日期回写（`rewrite_folder_index_dates`）、胶片条几何与滚轮映射（`model/filmstrip.rs`）、预览缩放（1:1 哨兵换算 / 滚轮指数折算 / 光标锚点，`model/preview_math.rs`）|

---

## GPUI 前端参考

> 技术栈：Rust + GPUI（经 gpui-kit 0.12.0：Dock / 组件库 / 双区色彩系统）。**单进程、无 WebView、无 IPC、无 TS 绑定**。
> 逐节设计规范见 `docs/gui-design-manual.md`（GPUI 版手册）。

### 架构概述

- **状态中心**：`AppState` 是唯一的 GPUI 实体，各视图 `cx.observe(&app)` 后重绘；`state/engine_ops/` 是调同步引擎的唯一桥，没有 command/事件/IPC 那一层
- **工作区**：`views/dock_panels.rs` 用 gpui-kit Dock 组装左右停靠区与中央主视图（原 `activity_bar.rs` 与 `source_bar.rs` 已移除，整合进 `40px` `header.rs` 与 `filter_bar.rs` 独立动作栏）；面板靠 `panel_name` 持久化，`set_locked(true)` 锁重排不锁拖宽；边缘宽度写回 `AppConfig.leftPanelWidth/rightPanelWidth`
- **主视图**：`ViewMode` 驱动 grid / preview（含 1:1 导航小图与 `C` 双图对比）/ slideshow / stats（鸟种名录 Species Atlas）；`views/` 下另有 filmstrip、filter_bar、histogram、left_panel、right_panel/（components / info / adjustments / subject_review / copy）、header（含 `显示` Popover 与光圈熄灯）、status_bar、context_menu、dialogs/
- **纯逻辑**：`model/`（adjust / atlas / duplicates / ebird / export / filter / sort / stacks / burst / preview_math / best_frame / filmstrip / subject_review 等）不依赖 GPUI，内联单测——筛选/排序/堆叠/连拍/预览数学/调整换算/鸟种分类与 12 月观测节律都在这里
- **图片**：`image/`（`ImageManager` 进程内解码 + 缓存：缩略图 → 2560 显示母版 → 1:1 全分辨率）；**复制到剪贴板**（Ctrl+C / 预览工具条「复制」）在 `state/engine_ops/`：常规格式走 `state/clipboard_file.rs` 把**源文件原字节**按它自己的 MIME + `text/uri-list`（文件路径）挂上剪贴板（不解码、不重编码；Wayland = `wl-clipboard-rs` 多 MIME，X11 = 自写 selection 服务器），RAW / 平台不支持时回退「解码全尺寸 RGBA → arboard PNG」——**两条路径都在后台线程**（GPUI 自带的剪贴板在 Linux 只写文本，图片项会被静默丢弃）
- **交互**：`actions.rs` 定义 action，`app.rs` 注册 94 条 `KeyBinding`（PhotoBrowser 58 / SubjectReview 17 / Import 17 / 全局 2）并分发（评分/旗标/色标/识别/校核/视图切换/幻灯片/缩放/`Ctrl+F` 检索/`C` 双图对比/剪贴板复制/主体框居中/熄灯模式等）
- **主题**：`theme/`（双区色彩架构：Zone B 锚定 Obsidian Slate Dark / Archival Herbarium Light 壳体，Zone A 严格 `chroma = 0` 五档校准画布，4 套命名强调色预设林苔/翠羽/暖岩/极简墨白 + HCT 自定义，`semantic_colors(cx)` 统一输出语义色，`BORDER_WIDTH = 0.5px` 统一发丝线）

### 日志（tracing 统一管道）

- `crates/photo-ui/src/logging.rs` 在 `main()` 安装全局订阅者，落盘滚动日切文件 `<配置目录>/logs/ftpt.YYYY-MM-DD.log`（Linux 即 `~/.config/pt/logs/`，与 `~/.config/pt/config.toml` 同级），保留 14 份；`PHOTO_LOG_LEVEL` 覆盖级别（debug 构建默认 DEBUG、release INFO）；stderr 同步输出（`cargo run -p photo-ui` 控制台可见）
- `tracing_log::LogTracer` 把 rawlib 等第三方 `log::*` 接入同一管道；`WorkerGuard` 由 `main` 持有到进程退出，否则非阻塞 writer 会丢缓冲日志
- 日志目录经 `logging::log_dir()` / `today_log_file()` 暴露（设置页展示与打开）

---

## 近期修复记录

- **2026-10-14 feat(photo-config/photo-ui)：观片人机工程三件套 —— 熄灯模式(L) / 观片背景四档 / 主体框居中(Z)**：
  起因是把 HTML 原型（`prototype/index.html`）的设计落到产品。先做了一轮比对，结论是
  **原型里大半“新功能”产品早就有**（自动前进 `auto_advance_after_mark`、真实直方图+剪切、
  色标 6–9、物种/镜头筛选、列数下拉、多选、主体框+Shift 框选、批量撤销、连拍选优徽标、
  网格色标条），真正的增量只有三块，按用户拍板**只做这三块**（导入与对比视图是产品 2026-09-25 /
  2026-09-19 刚删掉的，不加回；主题保持 Material You 浅/深不动）。
  **① 观片背景**：`AppConfig.viewing_background: ViewingBackground`（Black / Charcoal 默认 /
  MidGray / Gray18，`rgb()` 给出底色），设置页「照片网格与堆叠」加四档分段按钮；
  作用点是**画布**：`#photo-grid-viewport`、`#photo-preview-viewport`、幻灯片（原来两处硬编码
  `rgb(0x0a0a0a)`）。**刻意不随明暗反转**——观片底色的意义是“已知亮度的参照”，跟着主题变会让
  同一张照片观感莫名变化。
  **② 熄灯模式（L）**：`AppState.lights_out` + `theme::lights_out(el, on)` 助手（关时原样返回、
  **不包额外容器**，正常路径布局与从前逐字节一致）：顶栏/自绘标题栏/左右活动栏/状态栏 + 
  **非中央**的停靠面板淡到 `LIGHTS_OUT_OPACITY = 0.12`；顶栏加一个月亮/太阳图标按钮（`selected` 态）。
  与「隐藏面板」(Ctrl+[ / Ctrl+]) 是两件事：淡出**不重排布局**，照片显示尺寸不变、按下不跳。
  `DockPanel` 按 `kind != Center` 判断（淡的是侧栏，不是整块 DockArea——后者会把照片一起淡掉）。
  **③ 主体框居中（Z）**：`preview_math::subject_center_transform(bbox, natural, container, fit)`，
  纯函数：把归一化检测框放大到视口 `SUBJECT_FILL = 0.7` 并居中，倍率按 `zoom_bounds` 夹紧、
  pan 按 `clamp_pan_axis` 收边，口径与其余预览函数一致（`encode_zoom` 吸附哨兵值）；
  `AppState::center_on_subject` 网格态先切单图，三条守卫（未选中 / 无检测框 / 视口未就绪）只给
  状态栏提示、不动当前缩放；预览工具条加「主体」按钮。
  **验证（先红后绿 + 像素核对）**：`cargo test` 全绿（photo-config 29→**30**：四档往返+缺键回退+底色互异；
  photo-ui 148→**149**：主体框居中四条——居中/占位、角落收边、退化输入 None、倍率上限）；
  新增无头冒烟 **`viewing_smoke` 18 项 ALL PASS**（四档背景写配置+幂等、熄灯翻转+**布局不变**（停靠区
  宽度与显隐快照对比）、网格态按 Z 先切单图、视口回填 `Some((600.0, 572.0))`、无检测框守卫、
  **实测检测框中心落在视口中心 300.0,286.0 vs 300.0,286.0**、占位水平 0.700、角落不留白）；
  回归：`lease_smoke` / `a11y_smoke` / `filter_bar_smoke` / `culling_smoke` 全过，
  `cargo check --workspace --all-targets` 0 warning。
  **像素级核对（Xvfb + import + 与渲染无关的强制初始态）**：把 `lights_out` 临时置 true 跑真实二进制
  （`env -u WAYLAND_DISPLAY xvfb-run -a ./target/debug/ftpt`），与正常态逐像素对比：
  标题栏 99.4% 像素变化、左右活动栏 ~100%、状态栏 100%、顶栏 28%、**左右停靠区只有 19.2%/17.4%**、
  中央画面 0.5%（照片与胶片条不动）。停靠区比例低是**预期**：面板表面色与窗口背景色同为
  `#121416`，淡到 12% 前后同色（变的是面板里的文字/卡片）——在深色主题下“淡出”的可感程度本来就弱于浅色主题，
  这一条如实记下。观片背景则在画布处直接取到 `#2a2c33`（MidGray）✓。
  **未验证**：L / Z 的真机键盘手感（Xvfb 无 WM、窗口拿不到输入焦点，合成键鼠事件投递不到应用——
  这两条键位目前只由 `viewing_smoke` 的 `dispatch_action` 通路覆盖，与真实按键是同一分发入口但
  少了平台层）；观片背景在浅色主题下的观感同样没目检过。
- **2026-10-10 feat(photo-engine/photo-config/photo-ui)：可移动设备（SD / CF / CFexpress）上默认跳过 RAW + JPG 放大超过母版即切全分辨率原图**：
  两件事，用户口径：①「如果打开的文件夹在 SD 卡或者 CFexpress 这种设备的时候，默认跳过 raw，
  不显示 raw，只预览 jpg」；②「我看你的 jpg 的解码不是全分辨率解码」。
  **① 设备判据**：把导入功能里那套可移动盘检测（随 import 一起删掉的 `detect_removable_drives`）
  抽成独立模块 `crates/photo-engine/src/removable.rs`：Linux 解析 `/proc/mounts` 找**最内层**
  覆盖该路径的挂载点（整段前缀匹配，`/mnt/sdcard2` 不会被 `/mnt/sdcard` 吃掉）+
  `/sys/class/block/<dev>/removable` 或 sysfs 上的 `usbN`；Windows `GetDriveTypeW`。
  **刻意保留**「挂载点必须在 `/run/media`、`/media`、`/mnt` 之下」这道闸门：系统盘本身就是
  SD 卡（树莓派 / Live USB）时 `/` 也是可移动设备，不加闸门会把所有目录都判成卡上。
  `scanner` 新增 `ScanOptions { skip_raw }`（`scan_directory_with` /
  `scan_directory_recursive_with`，旧入口保持默认行为），在**收集阶段**就剔除 RAW——后面的
  EXIF / 缩略图 / folder_db / 识别全都不碰它们。`AppConfig` 加 `skip_raw_on_removable`
  （默认 true，缺键回退默认；关掉则一律扫 RAW），判定在 `engine_ops::start_scan`：可移动设备 +
  开关开启 → `state.scan_skip_raw / scan_removable_device`，状态栏说清原因（「<卷标> 上已默认跳过
  RAW（设置 → 文件扫描 可关闭）」）——不说这句用户会以为卡里的 RAW 丢了。F5 / 删除 / 撤销 /
  批量操作这些重扫复用同一条判据（批量操作的重扫也带同口径，否则会出现「选中的文件在重扫里找不到」）。
  设置页加开关，切换即按新值重扫当前视图。冒烟钩子 `removable::set_removable_override(prefix, label)`
  （无头环境没有真读卡器，覆盖与真机走同一条判据代码路径）。
  **② JPG 全分辨率**：旧实现只有**正好**落在 1:1 哨兵（`preview_zoom == 0.0`）才把显示源换成原文件；
  而滚轮是 1.2× 一格的连续缩放，落进哨兵那点容差几乎不可能——于是 2560 母版之上到 100% 之间的每一档
  看到的都是「放大的母版」（用户报的糊）。判据抽成纯函数
  `model::preview_math::{wants_original, wants_raw_full}`：**1:1 哨兵 或 显示像素超过母版**就切
  全分辨率源（常规图 = 原文件，由 gpui 自己解；RAW = 后台全尺寸 AHD 母版）；有调整仍不切（原文件没有
  烘焙参数，走 `want_full_adjusted` 那条链路）。保留哨兵是因为母版是**重新编码**件：像 1600×1200
  这种小图母版本来够清晰，但 1:1 仍应给真原文件（`culling_smoke` 原有的「1:1 必须有底座」就是这条）。
  切换原图时的秒级等待由已有的母版底座 + 「正在载入原图」兜住（2026-10-01 那两条）。
  **验证（先红后绿）**：新增单测 engine +7（挂载点解析 / 整段前缀 / 最内层挂载点 / 覆盖钩子 / scanner
  两个入口跳过 RAW）、config +1（默认开 + 缺键回退 + 关掉往返）、photo-ui +2（`wants_original` /
  `wants_raw_full`）；`cargo test -p photo-engine -p photo-config -p photo-ui` 全过
  （本次运行 228+1 ignore / 26 / 136），`cargo check --workspace --all-targets` 0 warning。
  冒烟：`rescan_smoke` 15→**22 项**（卡上只留 JPG / JPG 照常显示 / 记下跳过标记与设备名 / 状态栏说明 /
  F5 仍跳过 / 撤销设备判据后 RAW 回来且标记复位），`culling_smoke` 加 1 项（zoom=6.0、显示宽 4488 >
  2560 且非哨兵 → 底座在场）。红跑一（把 `skip_raw` 强制 false = 旧行为）：`rescan_smoke` **4 项
  精确失败**（「卡上默认不显示 RAW（["card.jpg","card_raw.NEF"]）」等）；红跑二（把 `use_original` 换回
  「只认哨兵」的旧口径）：`culling_smoke` 新增那条精确失败（`底座 false`），而同时「1:1 必须有底座」
  仍过——两条判据各自独立。`lease_smoke` / `adjust_smoke` / `stats_smoke` / `a11y_smoke` /
  `folder_picker_smoke` / `batch_ops_smoke` 回归全过。
  **未验证**：真机读卡器——本环境没有可移动设备，`is_removable_path` 的真机分支（读 `/proc/mounts` +
  sysfs）只由纯函数单测与覆盖钩子覆盖，没有在真 SD / CFexpress 卡上跑过；RAW 的 1:1 目检同样缺素材。

- **2026-10-01 feat(photo-ui)：高倍放大/1:1 补「加载中」反馈（两段等待各给各的）**：
  用户接着上一条问「加个 loading 行不行」。高倍放大要等两截：① 引擎解出全分辨率（RAW 全尺寸 AHD
  是秒级；调整链路还要等滑杆停手才发起）；② gpui 把字节解成纹理（44MP 同样秒级，期间 `img`
  什么都不画）。两截此前都只靠「垫着的母版」硬扛，屏幕上没有任何解释。
  **做法**：① 图片视口居中一个胶囊（`ProgressCircle` 不定量转圈 + 「正在解码原图…」/
  「正在渲染全分辨率…」，观察点 `preview-loading`），**只在请求真的在飞时显示**
  （`preview_full_request` / `preview_full_toned_request`；滑杆没停手时调整链路故意不发起渲染，
  那时挂「正在渲染…」是假进度）——所以判断条件带上在飞标记，不只看「源还没就绪」；
  ② 显示层统一成一个带 id 的 `img`（分支只决定 `ImageSource`），挂 `with_loading` 占位兜
  gpui 侧纹理解码那段（200ms 后才出现，不会闪）。颜色显式传进 helper：`with_loading` 闭包是
  `'static`，拿不到 `cx`/`theme`。
  **验证（先红后绿）**：`adjust_smoke` 新增 2 条——把状态摆到「请求已发出、帧还没回来」那一帧
  （真实状态；同 (path, 参数) 在飞时 `request_adjust_full` 会去重，所以不会另发一次）：
  `OK: 全分辨率帧未就绪时显示加载胶囊（zoom=6.00 viewport=Some((600.0, 572.0)) adjust_active=true
  toned_ready=false request=true）`，放开在飞标记后真跑一次全分辨率渲染 →
  `OK: 全分辨率帧就绪后加载胶囊消失（ready=true, pill=false）`（不是永远挂着的假进度）。
  红跑：把 `busy_label` 恒置 `None`（旧行为）→ 第一条精确失败。
  `cargo check --workspace --all-targets` 0 warning；`cargo test -p photo-ui` **134**；
  `culling_smoke`（含母版底座与滚轮那几条）、`a11y_smoke`、`stats_smoke` 全过。
  **未验证**：②（`with_loading` 占位）没有冒烟覆盖——它在无头环境里窗口只有几十毫秒，抓不稳；
  真机看的是「放大→转圈→糊图→清晰图」这条链。
- **2026-10-01 fix(photo-ui)：放大到一定程度白屏 2 秒才出 RAW 解析图（母版底座）**：
  用户报「放大到一定程度会白屏显示然后过 2 秒显示 raw 的解析图」。**根因**：显示尺寸超过母版
  （2560）时渲染层换真图源——RAW 是后台 AHD 全尺寸解码出的 `Arc<Image>`，常规图是直接渲染原文件。
  但 gpui 的 `img` 拿到**字节**之后还要把它解成纹理（`use_asset` → 后台解码，44MP 约秒级），
  这期间 `img` 的 paint 什么都不画（`img.rs` 的 `use_data() == None` 分支，没有 `loading`/
  `fallback` 替换元素时完全空画）——露出的是预览容器的底色，浅色主题下就是白屏；解码完
  `cx.notify` 再重绘，图才出现。**修法**：把**已经就绪的母版**垫在真图源下面（`backdrop_master`：
  `one_to_one || full || full_toned` 时才画）：解码期间看到的是放大后的母版（糊，但不白），
  就绪后被不透明的原图盖住；观察点 `preview-image-backdrop`。底座是带 id 的绝对定位叠加层，
  与「视口上的滚轮 / 拖拽」不冲突（事件照旧冒泡）。
  **验证（先红后绿）**：`culling_smoke` 新增 2 条——「适应窗口（显示源就是母版）没有底座、
  1:1（显示源换成原文件）必须有底座」（红跑：把 `backdrop_master` 恒置 `None`，实测
  `适应 false，1:1 false` 精确失败）；「底座在场时滚轮仍能缩放」（显示宽 1600 → 1333，
  证明叠加层不吞输入）。`cargo check --workspace --all-targets` 0 warning。
  **未验证**：真机 RAW 目检——本环境没有 RAW 素材（`preview_full_smoke` 需要含 RAW 的目录，
  同样跳过）；JPEG 的 1:1 走的是同一条「另一张图源要先解码」的路径，冒烟钉的就是它。
- **2026-10-01 fix(photo-ui)：单张视图滚轮不能舒畅放大缩小（滚轮 = 光标锚点连续缩放 + 1:1 哨兵换算）**：
  用户报「放在图片上滚动的时候不能舒畅放大缩小」。**两个根因**：
  ① `views/preview.rs` 的滚轮口径是「有得滚就让给滚动」——放大一格后图片必然溢出视口，下一格滚轮
  立刻改去平移，于是**纯滚轮再也缩放不了**（只有 Ctrl/Cmd+滚轮能继续缩）；
  ② `preview_zoom` 的 `0.0` 是「1:1」**哨兵值**，真实倍率是 `1/fit`，而 `app.rs` 的 `ZoomIn/ZoomOut`
  按 `1.0` 折算 → 在 1:1 按 `+` 落到 `fit × 1.25`（实测 1600×1200 / 780px 视口 = **0.584 倍原图**，
  比 1:1 小一半，图反而缩了）。
  **修法**：① 纵向滚轮 = **以光标为锚点连续缩放**（指数映射 `1.2^(px/150)`：一格 20%、触控板按
  比例连续；锚点复用已有却没人调用的 `pan_after_cursor_zoom`），横向分量（Shift+滚轮 / 触控板横向）
  仍是平移；② 哨兵换算收进 `model::preview_math::{effective_zoom, encode_zoom, zoom_step, cursor_zoom}`
  ——`0.0` → `1/fit`，落在 1:1 / 适应窗口附近吸附回哨兵（渲染层据此切原图），上限改成
  `max(10, 1/fit)`（超大原图的 1:1 不被 10 封顶）；③ 视口原点不新存：用图片在窗口里的 bounds 减去
  它在容器里的偏移反推（与「鼠标事件 = 窗口坐标」同一条纪律，少一个会写错的中间量）；④ 渲染侧的
  `fit` 与状态侧同源（`preview_fit` + `PREVIEW_PAD`），否则 1:1 哨兵与适应窗口会各算一套。
  **验证（先红后绿）**：`culling_smoke` 新增 6 条断言——普通滚轮放大 1.000→1.200 / 小增量
  1.200→1.245 / 反向缩回适应窗口 1.000 / **非中心派发滚轮后光标下归一化坐标 0.390,0.394 →
  0.389,0.395 不动** / 横向分量仍平移且缩放不变 / 1:1 按 `+` 绝对倍率 1.250。
  红跑一（把旧「有得滚就让给滚动」放回视图）：**3 条精确失败**——`1.200 → 1.200`（放大一格后
  再也缩不动，正是用户报的现象）、反向滚轮缩不回、光标锚点无变化；
  红跑二（把旧哨兵换算放回 `ZoomIn`）：`1:1 按 + 绝对倍率 0.584`（旧实现把图缩小了）精确失败。
  `cargo test -p photo-ui` 131→**134**（哨兵换算 / 滚轮指数折算 / 光标锚点三条纯函数单测）；
  `cargo check --workspace --all-targets` 0 warning；`adjust_smoke` / `a11y_smoke` / `stats_smoke` /
  `filmstrip_virtual_smoke` 回归全过。**未验证**：真机手滚（冒烟走真实平台输入路径注入
  `MouseMove` + `ScrollWheel`，真鼠标 / 触控板的增量形状只能目测）；`preview_full_smoke` 需要
  含 RAW 的目录，本环境跳过（打印「跳过：未提供含 RAW 的目录」）。
- **2026-10-01 fix(photo-ui)：单张视图底部胶片条不带 Shift 滚不动（普通滚轮映射到横向）**：
  用户报「单张视图底部的缩略图列表，我希望能鼠标滚轮滚动，不要加 shift」。**根因**：胶片条是
  `h_virtual_list`（gpui-base），它的滚动容器内部 `.overflow_scroll().lock_scroll_axis()` 把
  `restrict_scroll_to_axis` 置 true；`paint_scroll_listener` 里只有「`delta.x` 非零」或
  「未锁轴且另一轴不是 Scroll」才会动 `offset.x`——**普通滚轮只给 `delta.y`，整条被丢掉**
  （纵向也没有滚动范围），只有平台层把 Shift+滚轮换成 `delta.x` 时才动（X11 `make_scroll_wheel_event`、
  Wayland `state.modifiers.shift → HorizontalScroll`）。手册 §9.6 本来就写着「滚轮纵向 → 横向」，
  是**实现漏了这条**。**修法**：在胶片条**外层容器**上接 `on_scroll_wheel`（`views/filmstrip.rs`，
  内部列表照旧处理 Shift / 触控板的 `delta.x`，两个分支互不重叠）→ `AppState::scroll_filmstrip_by_wheel`
  → 纯函数 `model::filmstrip::wheel_scroll_offset` 取**主导分量**映射到横向并钳在 `[-max_offset, 0]`。
  取主导而不是相加：触控板斜向会同时给两个分量，相加等于一次滚两倍；两端必须自己钳
  （`ScrollHandle::set_offset` 只写值，钳制发生在下一次布局）。**验证（先红后绿）**：
  `filmstrip_virtual_smoke` 7→**10 项**——除原有横向 `delta.x` 一条外，新增「不加 Shift 的纵向
  滚轮滚胶片条」+ 两端钳制两条；把 `.on_scroll_wheel` 整块去掉重跑，实测偏移 `0 → 0`（新增两条
  精确失败，正是用户看到的现象）；恢复后 10/10 全过（`0 → -300`、右端 `-101230 / -101230`、左端 `0`）。
  `cargo test -p photo-ui` 128→**131**（`model::filmstrip` 三条滚轮映射单测：Shift/触控板分支、
  斜向取主导、两端与零增量）；`cargo check --workspace --all-targets` 0 warning；
  `stats_smoke`（预览胶片条 16 项）、`a11y_smoke` 回归全过。**未验证**：真机鼠标手滚
  （本环境只能注入 `TestWindowExt::scroll`，与原生滚轮走同一条平台输入路径）。

- **2026-09-25 fix(photo-ui)：点「最近打开」的 × 会把那个目录打开（子元素没掐断点击冒泡）**：
  用户报「最近打开点击删除直接切换到这个目录了」。**根因**：左栏目录行的行尾星标 / × 只是父行的
  **子元素**，而 GPUI 的点击在 **bubble 阶段**逐层向上派发（hit-test 只决定从谁开始）——父行
  「打开这个目录」的 `on_click` 照样会收到这次点击，于是「× 移除记录」和「打开该目录」一起执行
  （旧注释「GPUI 命中取最上面的元素，所以点星标 / × 不会同时触发整行」是错的）。**修法**：两个子元素
  的 handler 里先 `cx.stop_propagation()`（星标同病同修），并给两个元素补 `.test_support()` 观察点，
  注释改成写明 bubble 语义。**验证（先红后绿）**：`folder_picker_smoke` 12→**16 项**——新增两条用
  **真实鼠标事件**（`gpui_kit::test::TestWindowExt::click`，hit-test + down/up + bubble）点星标 / ×：
  红跑（去掉两行 `stop_propagation()`）实测 **6 项失败**——`current_dir` 变成被点的那行
  （`.../other`）、`scan_generation` 1→3、`last_directory` 也跟着变成 other（第 6 段连带失败），
  正是用户看到的现象；恢复后 **16/16 全过**（扫描世代 1→1）。`cargo check --workspace --all-targets`
  0 warning；`cargo test -p photo-ui` 119 项；`lease_smoke` / `a11y_smoke` 回归全过。

- **2026-09-25 refactor：整体移除「导入」功能，只保留「打开文件夹…」**：
  用户拍板「把导入给删除了，只留下一个打开文件夹操作」。**删除面**：`photo-engine` 的 `import.rs`
  （1692 行）与 `import_history.rs`、`examples/drives_check.rs`；`photo-ui` 的 `state/import.rs`（1395 行）
  与 `views/dialogs/import_dialog.rs`（1560 行）；`AppState.active_dialog` 的 `Import` 变体与 8 个导入字段
  （`import` / `import_dest_input` / `import_rename_input` / `import_scroll` / `import_review_scroll` /
  `import_preview` / `_import_input_subs` / `import_resize_drag`）；`main.rs` 的 `--import <挂载点>`
  命令行入口；`photo-config` 的 `import_dir` / `import_recipe`（连带 `ImportRecipe`）/
  `import_dialog_width/height`（旧配置文件里的这些键由 serde 静默忽略，不影响加载）。**留下的**：
  左栏文件树顶部按钮从「导入照片...」改成「打开文件夹...」（派发 `OpenDirectory`，与 Ctrl+O / 活动栏 /
  空态按钮同一条通路）。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test -p photo-engine -p photo-config`
  190+1 ignore / 22 全过（engine 少 21 条随 `import.rs` 删除，photo-config 少 1 条 import_dir 往返）；
  `cargo test -p photo-ui` 119 全过（少 1 条在导入弹窗里）；无头冒烟 `lease_smoke`（16→9 项，删掉导入
  弹窗与端到端四条）、`stats_smoke`（17→16，删掉导入弹窗滚动区）、`folder_picker_smoke` 12 项、
  `rescan_smoke` 15 项全过。手册 §10.3 与 todo 的导入条目已同步。

- **2026-09-25 fix(photo-ui)：切到单张后底部胶片条没跟着定位（滚动条停在最左）**：
  用户报「切换到单张的时候底下的滚动条没有同步定位」——单张态底部胶片条一直停在第 0 张，当前那张在
  视口外，得手动拖滚动条才找得到自己。
  **修法**：① 把胶片条几何（项宽 96 / 间距 6 / padding 8 + 内容宽公式）从视图里抽到 `model/filmstrip.rs`
  ——「滚动到当前那张」要按同一套公式反推偏移，两处各写一份必然漂移；② 纯函数
  `ensure_visible_offset`：已经在可视区就返回 `None`（不动），否则**居中**并夹到 `max_offset`；
  ③ `AppState::sync_filmstrip_to_active(key)` 以「扫描世代 + 主选中项」为键，**只在换了图之后做一次**
  ——用户手动拖动胶片条时主选中项没变，不会被每帧拽回；④ 视口尺寸要等胶片条布局过一次才有，所以调用
  放在 `views/filmstrip` 的 `defer_in` 里（与筛选栏同步候选同一手法），改完偏移再 `cx.notify()`。
  渲染期只有 `&AppState`，而 `ScrollHandle` 本身是 `Rc<RefCell<_>>`，所以同步进度用 `Cell` 记。
  **验证（先红后绿）**：`stats_smoke` 15→**17 项**——预览态 16 张里选最后一张：红跑（关掉同步）
  实测偏移停在 `0`、当前项在内容坐标 1538 处（视口宽 780）看不见；恢复后偏移 `-862`（滚到内容末端，
  当前项进可视区），并且「没换图时偏移不再变动」也过。`cargo test -p photo-ui` 116→**120**
  （胶片条几何 + 定位四条单测）；`cargo check --workspace --all-targets` 0 warning；
  `lease_smoke` / `context_menu_smoke` / `a11y_smoke` 回归全过。

- **2026-09-25 fix(photo-ui)：点击「最近打开」后界面是空的 —— 顶层没照片时自动包含子目录**：
  用户报「我点击最近打开后没有自动加载数据，空的」。**根因**：卡上的源目录根下只有 `DCIM/`，照片都在
  子目录里，当初是用「仅添加并浏览」（**显式递归**）打开的；而之后点「最近打开」那一行重开时，左栏目录行
  的点击一律按 `AppConfig.include_subdirectories`（默认**单层**）扫 → 顶层 0 张 → 界面全空（文件其实都在
  盘上）。同一路径也解释了「启动恢复上次目录」为什么可能是空的（`last_directory` 从 2026-09-25 起才真的会写）。
  **修法**：`start_scan` 完成后，如果**这次是打开另一个目录**（不是重扫当前视图）且顶层一张照片都没有，
  就自动改成包含子目录再扫一次，并在状态栏说明（随后由收尾的「扫描完成，共 N 张」接上）。判据里的
  「换了目录」（`previous_dir != dir`）是刻意的：F5 / 删除 / 撤销这类**重扫当前视图**不动，否则删掉顶层
  最后一张后会悄悄把视图改宽（`rescan_smoke` 第 8 段钉的就是这个语义）。自愈后的视图模式是递归，
  所以后续 F5 不会再变空。
  **验证（先红后绿）**：`rescan_smoke` 12→**15 项**——第 9 段建 `card/DCIM/100_CANON/card.jpg` 后打开
  `card/`（单层）：红跑把自愈关掉，实测列表是 `[]`、3 项失败（正是用户看到的「空的」）；恢复后 15/15 全过
  （含「F5 之后卡里的照片还在」）。`cargo check --workspace --all-targets` 0 warning；`cargo test -p photo-ui`
  **116 项**；`folder_picker_smoke` / `stats_smoke` / `context_menu_smoke` / `batch_ops_smoke` 回归全过。

- **2026-09-25 fix(photo-ui)：复制图片不再卡死，并改成「源文件原字节 + 文件路径」**：
  用户报「复制图片会导致卡死」。**根因**：arboard 在 Linux 上的 `set_image`（X11 与 Wayland 两条路径都是）
  会**同步把 RGBA 编码成 PNG**，而这一步以前写在 `async_cx.update` 里（**主线程**）——3000×2000 噪声图实测
  独占 UI 线程 **3867ms**，39MP 只会更久。
  **第一刀**：解码与写剪贴板一起挪进后台 executor，前台只更新状态栏（并先给一条「正在复制…」）。
  **第二刀（用户拍板「直接把源图片复制进剪贴板」）**：不再重编码，新增 `state/clipboard_file.rs`：
  - **Wayland**：`wl-clipboard-rs`（arboard 的底层依赖）的 `copy_multi` 一次挂 `image/jpeg`
    （**源文件原字节**）+ `text/uri-list`（文件路径）+ 自动附带的 UTF8 文本；库内部起线程服务、立即返回、
    出错同步返回（**不 fork**，避免多线程进程里 fork 的坑）；
  - **X11**：自己写最小 selection 服务器（`x11rb`，同样已在依赖树里），应答 `TARGETS` / `TIMESTAMP` /
    图片 MIME / `text/uri-list` / `UTF8_STRING`；数据由常驻线程持有，新一次复制顶掉旧的（旧线程收
    `SelectionClear` 后退出）。
  RAW（没有可直接粘贴的 MIME）与「原字节路径失败」时**回退**老的「解码 → arboard PNG」；回退也可用
  `PHOTO_CLIPBOARD_LEGACY_PNG=1`（或 `clipboard_file::set_legacy_png`）强制触发，供冒烟 / 诊断。
  状态栏区分两条路径（「已复制 X（image/jpeg 原文件 + 文件路径，未重编码）」vs「已复制图片到剪贴板…」）。
  **验证**：
  - `clipboard_smoke` 重做：小 PNG 仍能被 arboard 读回 64×48；大 JPEG 断言 `TARGETS` 含 `image/jpeg` +
    `text/uri-list`、**`image/jpeg` 与源文件逐字节相同**（7514371 字节，零重编码）、`text/uri-list` 等于
    `clipboard_file::uri_list`；再强制回退 PNG 路径，断言 arboard 读回 3000×2000，且**两条路径期间 UI 最大
    停顿都 < 400ms**（修前 3867ms）。冒烟里为此加了 x11rb 读剪贴板的小工具。
  - **Wayland 分支单独在隔离的嵌套合成器里验过**（`kwin_wayland --virtual --socket wayland-probe`，
    不碰用户会话）：`wl-paste --list-types` = image/jpeg + text/uri-list + 文本那几个；
    `wl-paste --type image/jpeg` 与源文件 `cmp` **逐字节相同**（676917 字节）；`text/uri-list` 是绝对路径。
  - `cargo test -p photo-ui` 113→**116**（MIME 映射、URI 百分号编码）；`cargo check --workspace --all-targets`
    0 warning；`context_menu_smoke` / `lease_smoke` 回归全过。
  **范围**：手写 selection 服务器只覆盖 Linux；Windows / macOS 继续走 arboard 的 PNG 路径
  （`copy_file_as_image` 在这些平台直接返回 Err，调用方回退）。

- **2026-09-25 feat(photo-ui)：左栏目录行补上「收藏 / 取消收藏」与「从最近打开移除」**：
  用户报「最近打开不能移除和收藏」。查下来这两个动作**在代码里根本不存在**：`favorite_dirs` 只被读来渲染
  （没有任何增删入口），`recent_dirs` 连移除都没有——上一轮刚把「最近打开 / 上次目录」接通落盘，但列表本身
  仍然是只增不减的死数据。
  **做法**：① `AppState::toggle_favorite_dir`（星标开关，返回切换后的状态）与 `remove_recent_dir`
  （只动列表，不碰磁盘），两个都同步 `AppConfig` 并 `save_config()`；移除的目录正好是「上次打开的目录」时，
  `last_directory` 一起退到新的第一条（否则下次启动又把它打开、再塞回列表）。② 左栏目录行加行尾操作：
  所有目录行有星标（实心 = 已收藏），「最近打开」另有 ×；星标 / × 是行的**子元素**，GPUI 命中取最上面的
  元素，所以点它们不会同时触发整行的「打开这个目录」。行 hover 补完整路径 tooltip。
  **顺带修排版**：父目录名上限 76→48px、图标内边距收紧——加两个按钮后主名字曾被挤到 ~36px（只剩
  「2026-...」），现在窄面板下也读得出「100_FUJI」这种短名。
  **验证**：`folder_picker_smoke` 7→**12 项**（星标加入收藏 → 再点取消收藏 → × 移除最近 → 运行时 /
  AppConfig / **重读配置文件**三处都掉，且移除最近不影响已收藏）；截图目检左栏三种行（子目录 / 收藏 /
  最近打开）；`cargo test -p photo-ui` **113 项**、`cargo check --workspace --all-targets` 0 warning、
  `lease_smoke`（左栏）回归全过。

- **2026-09-25 fix(photo-ui)：最近打开 / 上次目录从来没落盘（用户：「我浏览打开的目录没有了」）**：
  **根因**：`start_scan` 只把目录插进运行时 `state.recent_dirs`（左栏「最近打开」卡片读的就是它，所以
  **本次运行里看得到**），而 `AppConfig.recent_directories` **全仓没有任何地方同步**——`save_config` 的注释
  写着「收藏 / 上次目录 / 最近打开都由前端维护」，但前端从来没写过；`last_directory` 更极端：只有 `main.rs`
  读它（「启动自愈：恢复上次打开的目录」），**没有任何地方写**，是死配置。于是重启后最近列表回到配置里的旧值
  （新开的目录一个没有），自动恢复上次目录也从来没生效过。
  **修法**：`start_scan` 扫描成功后同时同步 `app_config.recent_directories` 与 `app_config.last_directory`
  并 `save_config()`（只在**真的有变化**时写盘，不是每次重扫都写）；顺手把语义改对——重复打开的目录**提到最前**
  （「最近」按最近使用排序），而不是第一次插入后就不再动。
  **验证（先红后绿）**：`folder_picker_smoke` 4→**7 项**，新增三条：写进运行时最近列表 / 同步进 AppConfig /
  **重读配置文件仍在**（唯一能证明「重启还在」的断言）。把同步块临时去掉重跑，后两条精确失败（`None / None`
  ——正是用户看到的「没有了」）；恢复后 7/7 全过。`cargo test -p photo-ui` **113 项**、
  `cargo check --workspace --all-targets` 0 warning、`rescan_smoke` 12 项、`stats_smoke` 15 项回归全过。

- **2026-09-25 fix(photo-ui)：目录选择对话框全线静默失效（「打开目录」点了没反应）**：
  用户截图报「打开目录失效了」。**根因不在我们的分发链**：派发 `OpenDirectory` → 处理器 → rfd 都跑到了
  （用假总线探测可证：portal 连不上时 rfd 立刻回退 zenity，框真弹出来）。问题是 **rfd 0.14 在 Linux 默认
  走 XDG portal（ashpd + zbus），而它在 GPUI 的 executor 上永远不返回**：真会话总线下
  `rfd::AsyncFileDialog::pick_folder()` 既不弹框、也不报错——`xdg-desktop-portal-kde` 的 journal 里连一次
  `parent_window` 记录都没有（请求根本没到 portal），而 rfd 自带的 zenity 兜底**只在 portal 报错时才走**，
  我们这里是**卡住**。于是「打开目录」静默失败、日志干净（最难查的那种）。同一个调用换成 zenity 立刻出框。
  **影响面**：photo-ui 里 5 处 rfd 目录对话框全中——打开目录（空态按钮 / Ctrl+O / 活动栏）、导入弹窗
  「浏览…」、导入目标根目录、批量操作目标目录、导出目标目录。
  **修法**：新增 `state/folder_picker.rs` 统一收口：Linux 上按桌面挑**会真的弹出来**的命令行选择器
  （KDE → `kdialog --getexistingdirectory`，其余 → `zenity --file-selection --directory`），两个都没装才退回
  rfd（Windows/macOS 仍走 rfd 原生对话框）；对话框放**独立线程**跑（不占 UI 线程，也不占后台执行器的
  线程池——用户慢慢挑目录时不该 parked 一个线程），前台 80ms 轮询取结果；取消 = 什么都不做，失败**写状态栏**
  （不再静默）。5 处调用点全部改走 `pick_folder_async`。
  **验证**：新增 `folder_picker_smoke` **4 项**（PATH 前置假的 kdialog/zenity，不弹真框）：KDE 优先 kdialog
  且路径解析正确 / kdialog 失败（退出码 2）回退 zenity / 取消（退出码 1）返回 None 而非报错 / **端到端：
  派发 OpenDirectory 动作后真的扫描了假选择器返回的目录**（这条就是「打开目录失效」的回归网）。
  `cargo test -p photo-ui` 111→**113**（`picker_order` 桌面优先序 + `parse_picker_output` 取值/空输出）；
  `cargo check --workspace --all-targets` 0 warning；`stats_smoke` / `export_smoke` / `batch_ops_smoke` 回归全过。
  **未在真机 KDE 上手点验证**：本地只有「真总线卡死 / 死总线兜底出框」两条对照证据，真对话框要用户点一次确认。

- **2026-09-25 feat(photo-ui)：导入弹窗把左栏来源合并成顶部来源条 —— 审阅区拿回整幅宽度**：
  用户看导入弹窗说「左边的空间合并到最顶上」。原布局是 LR 式一屏三列：左栏 240px 竖排
  「来源 / 当前来源 / 不搬运只看」三张卡片，但卡片下面大半是空白，审阅网格反被挤掉约两列。
  做法：删掉左栏，标题下方加一条**整宽的来源条**（`render_source_bar`）——**一行约 40px**：
  可移动盘 chip、当前来源路径（占满中间、太长省略）、三个动作按钮（浏览 / 重新扫描 / 仅添加并浏览）。
  `review_grid_metrics` 的可用宽度不再减 `LEFT_COL_W`（同宽弹窗下审阅网格多排约两列），该常量删除。
  手册 §10.2 表格与 §10.3 已同步（一屏三列 → 顶部来源条 + 两列）。
  **第二轮按用户反馈瘦身**：第一版做成了三张等高卡片（合计约 145px），还带着「来源 / 当前来源 /
  不搬运只看」三个小标题和一句「直接把来源目录打开到网格里浏览（递归），不动任何文件」；用户回
  「搞那么大干啥，缩小啊。文字精简」——于是压成上面这一行：三个小标题全删（路径与按钮自带语义），
  说明句收进按钮 tooltip，连「已扫描 N 个文件」也删（分诊条已有各类计数），只服务于大卡片的
  `bar_card` / `hint_line` 两个 helper 一并删掉。
  **验证**：GPUI 无头截图目检（临时 example 打开弹窗 + `import -window root`，用完即删）——
  1400×900 窗口与 950×720 窗口（弹窗被夹到最小 900px）两档都无溢出、三个动作都完整；
  `cargo test -p photo-ui` 110→**111**（新增 `test_review_grid_fills_available_width`：900–1600px
  各档下「列数 × 边长 + 间距」必须正好等于可用宽度——钉住那一对公式同步，以后再加/减一列或改
  右栏宽度时，忘了改另一边就会露白或溢出）；`stats_smoke` 15 项全过（导入弹窗视口 **549**）。
  **顺带修好一条早就红了的冒烟**：`stats_smoke` 的「右栏照片记录扩到 36 条 / 照片网格滚动条」
  自 `62e561c` 起就是红的——那笔提交给 `select_stats_species` 加了「源文件已失踪的索引行不进列表」
  的过滤，而这个 fixture 一直用**不存在的** `syn_*.jpg` 当占位 tile，34 条被整批滤掉、滚动范围恒为 0。
  现改为在 `dir/syn/` 下真的写 34 张图（放子目录，避开主目录的单层扫描），收尾把两个文件夹的索引行
  一起清掉。这条与上面的布局改动无关，是核对回归时发现的。

- **2026-09-25 fix(photo-ui)：多选删除后「所有图片都不显示了」—— 重扫丢掉了当前视图的递归模式**：
  用户报「我多选删除完成后，直接所有图片都不显示了，我是用导入然后选择仅仅添加并浏览的方式打开的」。
  **根因**：导入弹窗的「仅添加并浏览」走 `open_source_in_grid` → `start_scan(source, true)`，是**显式递归**
  的视图；而删除 / 撤销 / F5 / 批量操作后的重扫一律读 `AppConfig.include_subdirectories`（默认单层）。
  照片都在来源目录的子目录里（卡上的 DCIM/100_xxx 这种），退回单层扫描后顶层一张都匹配不上 → 列表变空。
  **文件没丢**（回收站只收了选中的那几张），纯粹是「视图模式被一次操作改掉了」。
  **修法**：① `AppState.scan_recursive` 记录当前视图的扫描模式（`start_scan` 每次写入），
  `include_subdirectories` 降级为「打开新目录时的默认值」；② 所有「重扫当前视图」的路径改用它
  ——删除后（`delete_paths`，本 bug 的直接原因）、Ctrl+Z 撤销后、F5（`Rescan`）、批量复制/移动/删除的
  作用域重扫、重命名作用域重扫；③ 顺带修掉设置页「包含递归子目录」开关里 `start_scan(entity, dir, true, cx)`
  的**硬编码 true**——关掉开关也还是递归扫，开关看起来失灵（改成传 `val`）。打开新目录的入口
  （启动恢复、左栏文件树、Ctrl+O、统计跳转、设置开关）继续按配置决定。
  **验证（先红后绿）**：`rescan_smoke` 5→**12 项**——递归视图被记录 / F5 保持模式 /
  **删掉顶层那张后重扫仍显示子目录里那张**（把 `delete_paths` 那行改回读配置重跑，实测列表是 `[]`、
  3 项失败，正是用户看到的现象）/ 删除后的重扫不把模式降级 / Ctrl+Z 后仍递归 / 按新值重扫回单层 /
  失踪文件剔除 + 预览槽位清理。回归：`cargo test -p photo-ui` **110 项**、
  `cargo check --workspace --all-targets` 0 warning、`batch_ops_smoke` 25 项、`context_menu_smoke` 31 项、
  `duplicates_smoke` 25 项全过。**未验证**：设置页那个开关只做了类型检查 + 代码评审（没有冒烟去点 switch），
  `val` 的接线是一行改动。

- **2026-09-25 fix(photo-ui)：批量选中后右键菜单只对一张生效 —— 动作分发把多选塌成了单选**：
  用户截图报「批量选择照片后很多的右键菜单又是只针对一张图片起效，比如识别，比如移动到回收站」。
  **根因**：右键处理器本身是对的（命中项已在选中集里就保留多选），但点击菜单项后的
  `engine_ops::apply_context_menu_action` **无条件 `state.select_single(命中项)`**——多选在动作分发
  的第一步就被塌成 1 张，而旗标/评分/识别/删除全都按 `mark_indices()`（网格/预览态 = 选中集）取作用域，
  于是「选中 5 张 → 右键识别」只识别 1 张，「移至回收站」的确认框也只报 1 张（弹窗文案「选中的 N 张」
  里的 N 跟着变 1）。**修法三处**：① `AppState::focus_selection_on`（命中项在选中集里 → **保留整批多选**，
  只把 anchor 移到命中项；不在选中集里 → 单选到它）取代无条件 `select_single`，网格/胶片条右键也改走它
  ——anchor 必须跟着走，否则「在预览中打开」「复制图片到剪贴板」这类只作用于一张的动作会落到
  anchor ?? 末尾那张（点谁却动谁）；② 单张动作显式按**命中路径**取图（复制图片不再读
  `primary_selected_meta`），「复制文件路径」多选时复制整个选中集（一行一个）；③ 菜单文案随作用域变
  （`AppState::context_menu_scope_count` → `photo_menu_items(in_preview, affected)`）：单选仍是
  「识别这一张」「评 5 星」，多选说「识别选中的 3 张」「评 5 星（3 张）」——只修行为不改文案，
  单选字面在多选下就是假话。顺带把 `ContextMenuAction::RecognizeThis` 更名 `Recognize`（它从来就是按
  `mark_indices()` 取作用域的）。
  **验证**：`cargo test -p photo-ui` 109→**110**（新增 `test_photo_menu_items_labels_scale_with_selection_scope`：
  单选 / 多选 / affected=0 兜底三档文案）；`context_menu_smoke` 21→**31 项** ALL PASS，新增的 10 项是
  端到端回归——批量选中 3 张后右键：菜单作用域 = 3、文案说「识别选中的 3 张」、Pick 写进整批 3 张、
  **多选不被塌成单选**、回收站确认框口径 = 3 张、确认后 3 张一起进回收站、Ctrl+Z 3 张一起恢复；
  `a11y_smoke` 21 项、`batch_ops_smoke` 25 项回归全过。**未验证**：真实鼠标右键的 UI 路径没注入事件
  （冒烟走的是 `open_photo_context_menu` + `run_context_menu_action`，与点击/回车同一条分发），
  标签与作用域的对应由纯逻辑单测 + 冒烟两侧钉住。**另**：本文档上面「无头冒烟」清单里
  `context_menu_smoke` 一直写的是 20 项，实际改动前是 21 项（这次一并核对了）。

- **2026-09-24 feat(photo-recognize/photo-config/photo-ui)：地区设置 —— 识别候选按「省级鸟种分布」裁剪（todo #19）**：
  用户报「我本地没有这个鸟也给我推荐了这个结果」。中国包是**全国**硬先验，别省的鸟会被全国推荐。
  做法：`AppConfig.recognition_region`（空串 = 全国）+ `Recognizer::with_region` 在装配时把 top-k
  检索裁剪到「该省有 GBIF 出现记录」的鸟种（非鸟标签与无分布数据的鸟种恒不过滤），设置页
  「识别与性能」加可搜索下拉 + 状态栏「地区: X」常驻标记。数据由 `bioclip_demo/data/build_bird_regions.py`
  用 GBIF 的 `facet=stateProvince&facetLimit=200` 单查询（~1s/种）生成 `data/taxon/bird_regions.json`
  （可选资产，1356 种 / 14678 条映射）。真照片对照：全国/浙江 top-1 都是东方白鹳 76.4%，
  陕西（该鹳 0 条记录）则把它排除、top-1 换成钳嘴鹳 71.8%。**踩坑见 todo #19**（子矩阵搬运
  把 `[dim, cols]` 行优先当列连续抄，单元测试用了同样的错布局所以是绿的——真照片验证才抓到）。

- **2026-09-24 feat(photo-ui/scripts)：补上最后两条 —— 网格/胶片条/右键菜单的无障碍语义（#13.4 后半）+ 发布包校验通道（#15）**：
  用户说「把剩下的两条补全」。两条的共同难点都是**怎么在 Linux 上验证**，本轮把「无法验证」变成了「有回归网」。
  **① a11y 语义（#13.4 后半「网格无表格语义」）**：先纠正我上次的悲观判断——GPUI（gpui-pre 0.3.4）
  **有完整的 AccessKit 语义 API**（`role` / `aria_label` / `aria_selected` /
  `aria_row_index` / `aria_column_index` / `aria_row_count` / `aria_column_count` …），
  X11 与 Wayland 后端都接了 `accesskit_unix::Adapter`；所以这条不是「写了也拿不到效果」。
  做法：网格容器 `Role::Grid`（名称 = 「照片网格：N 张照片，M 列，已选 K 张」+ 行列数）、
  行 `Role::Row`（+ 行下标）、格子 `Role::GridCell`（+ 行列下标 + 名称 + `aria_selected`）；
  胶片条 `Role::List` / 项 `Role::ListItem`；右键菜单 `Role::Menu` /
  项 `Role::MenuItem`（置灰项名称里明说「（不可用）」——a11y 没有 aria-disabled 通道，
  键盘高亮项报 `aria_selected`）。文案组合收在 `model/a11y.rs`（纯函数 + 4 个单测，
  缺项不补占位词）。
  **怎么验的（这条的关键）**：无头环境里 AccessKit 树不会真正下发（要 AT-SPI 客户端接入才激活），
  但 gpui-base 的 `ElementSnapshot` 在元素 prepaint 时**直接读原生 a11y 属性**，与有没有读屏无关——
  于是新增 `a11y_smoke` **21 项**用 `gpui_kit::test::TestWindowExt::find` 把
  role / label / selected 读回来断言，包括「选中态迁移」「名称随 3 星 + Pick 实时更新」「键盘高亮项报 selected」。
  代价：`[dev-dependencies]` 给 gpui-kit 开了 `test-support`，它连带打开 gpui 的
  `leak-detection`，于是 examples 里**冒烟必须 `std::process::exit(0)`**（见「已知陷阱」，
  `lease_smoke` / `clipboard_smoke` 本轮因此暴露并修好）。单元侧 photo-ui 92→**96**。
  **仍未做的**：行列下标属性（`aria_row_index` 等）已挂上，但 snapshot 不暴露它们、a11y 树又要 AT 才下发，
  所以冒烟只能断言 role/label/selected——索引属性靠代码评审与 GPUI 自身覆盖，这里如实标注。
  **② 发布包校验（#15）**：原缺口是「`package.ps1` 没法在 Linux 端到端跑」。本轮给脚本加了
  **`-VerifyOnly`** 开关（只做必需资产 + `data/taxon/VERSION` 字段校验、打印将要打进去的清单，
  不构建/不拷贝/不打包），并把 exe 名改成**平台感知**（Windows `ftpt.exe` / 其它 `ftpt`），
  于是校验逻辑跨平台可跑。为了真跑一次，用镜像下了 PowerShell 7.6.6 便携版
  （`https://ghfast.top/https://github.com/PowerShell/.../powershell-7.6.6-linux-x64.tar.gz`，直连 GitHub 不通），
  `pwsh scripts/package.ps1 -VerifyOnly` 在**真实仓库**上跑通：schema 1 / dim 768 / labels **93484**，
  清单里 `models/*.onnx + data/bird_catalog.db + data/taxon/{4 文件} + NOTICE/LICENSE/AGPL + exiftool/` 齐。
  **还做了 fail-closed 矩阵**（假仓库注入 4 种缺口，全部 exit=1 且报错精确）：整个 `data/taxon` 缺失 /
  缺 `zh_names.json` / `VERSION` 缺 `dim` 字段 / `Cargo.toml` 无 version 且未指定 `-Version`。
  **仍未验证的（真需要 Windows）**：`cargo build` 出来的 Windows 产物 + `DirectML.dll` 收集 +
  bsdtar 打的 zip 本体——脚本里那条 bsdtar 身份校验在 Linux 上就该失败（GNU tar 的 `-a` 不认 zip），
  这是有意设计；要在 Windows 上确认的是「产物能启动 + 包内资产齐全」。

- **2026-09-24 feat(photo-ui/photo-recognize)：把 todo 剩下的四项做完（#13.3 / #13.4 / #17 / #16）**：
  用户说「剩下的工作按优先度实施」。本轮按 价值/风险 排序：先做不依赖模型的两件 UI 能力，
  再做机械的小件，最后做必须真模型验证的识别增强。
  **① #13.3 镜头 / 物种多选筛选器**（原条目写「无方向键导航」，实际 GPUI 版**连控件都没有**）：
  `model/filter.rs` 加 `lens_options` / `taxon_options`（去重排序；物种候选必须含
  **各主体展示名**——筛选语义是「任一主体命中即保留」，只列顶层会让多主体照片的次要物种选不到）；
  AppState 持两个 gpui-component **Combobox**（多选 + 可搜索 + 自带方向键），Change/Confirm 写回
  criteria；候选随扫描世代**在渲染期经 `defer_in` 重建**（`set_items` 需要 Window，而扫描完成
  那一刻没有 window——这是本条的坑，见下）。筛选栏加两行 + 折叠行可清除 chip（清除要同时清
  criteria 与下拉选中集，否则下拉还勾着、再点一下筛选就回来了）。验证：`filter_bar_smoke`
  8→**17 项**（含渲染期自动同步、多值 = 命中任一）。
  **② #13.4 照片右键菜单**（原条目抱怨「无键盘导航」，实际**连菜单都没有**；而 gpui-component 的
  PopupMenu 全模块没有一处键盘处理，套用等于把缺口原样搬过来 → 自绘）：纯逻辑
  `model/context_menu.rs`（10 项、初始高亮、上下移动**跳过置灰项且到边界不环绕**）+
  `views/context_menu.rs`（背景层点空白关 + 卡片 240px 最大高、超出走 `scroll_area_v` 的
  track_scroll + Scrollbar、贴边往回收）+ 根视图 `on_key_down`（Up/Down/Enter；根视图持有焦点，
  菜单不抢焦点）+ `handle_escape` 第 0 优先级；`engine_ops::apply_context_menu_action` 一条分发
  服务点击与回车（打开预览 / 复制图片 / 复制路径 / 打开所在文件夹 / Pick / Reject / 清旗标 /
  评 5 星 / 识别这一张 / 移至回收站只弹确认框），目标已不在目录时诚实报错。网格 cell、胶片条、
  预览三处接上右键。验证：新增 `context_menu_smoke` **20 项**——含「10 项 × 28px 超过 240px
  最大高 → `max_offset` 真的 50px」这条（不是「有滚动条但滚不动」）。
  **③ #17 识别器空闲自动卸载**：`model/recognizer.rs::should_unload_recognizer` 纯判据
  （配置 0=关闭 / 未装配 / **识别进行中绝不释放** / 空闲未满阈值）+ `AppConfig.recognizer_idle_unload_minutes`
  （默认 **0 = 关闭**）+ `start_recognizer_idle_watch`（30s 一次；`PHOTO_RECOGNIZER_IDLE_TICK_MS`
  仅供冒烟压到秒级）+ 设置页 关闭/5/15/30 档位。`recognizer_last_used` 在识别起点与「识别进行中」
  的每个 tick 都刷新——否则「空闲很久 → 跑一个 5 秒的批量」会在批量刚结束时被判成空闲超时。
  验证：`region_smoke` 16→**19 项**，用**真实模型装配后**验证 busy 保护与自动释放。
  **④ #16 org_det 多框交叉验证**：`detect::class_is_consistent`（19 粗类 → 界/门/纲，规则逐条对齐
  `../bioclip_demo/src/detect.rs:186`）+ `pipeline::cross_validate_subjects`（分类后过滤，
  全丢时**退回整图识别**、index 重排连续、逐框 debug 日志）。
  **与 demo 的有意差别**：本仓名录兜底路径的 `TaxonMatch.ranks` 是空 vec（`catalog.rs:54`），
  demo 那边路径永远来自标签空间 → 没有分类证据时**一律放行**，否则走名录兜底的主体（置信度不低的
  那批）会被整批误判成误检。**位置更正**：`bioclip_demo` 不在本仓库，是兄弟目录 `../bioclip_demo`。
  验证：`cargo test -p photo-recognize` 27→**33**；真照片 `crates/rawlib/img.jpg` →
  东方白鹳 76.4% 无回归；`recognize_smoke` 5/5、`region_smoke` 19/19。
  **未复现到「误检框被丢」的真机场景**（org_det 不再有旧单类鸟检测器那种把花判成鸟的假框），
  该路径由 3 个单测覆盖——如实写在这里，不当成「已验证」。
  **踩坑（留给以后）**：① 需要 Window 的实体初始化（Combobox/输入框）只能放在 `AppState::build`
  或渲染期 `defer_in`，扫描完成那条回调里没有 window；② 无头冒烟里改 items 之后**必须
  `cx.notify()`**，否则渲染驱动的候选同步与滚动范围断言都不会发生（本轮 filter_bar_smoke
  第一次就踩了这个，第二处是「等 !is_scanning」在重扫开始前就通过）；③ 自绘菜单的「点空白关闭」
  用「背景层 + 卡片作后一个兄弟」实现（GPUI 命中取最上面的元素，不需要 stop_propagation）。

- **2026-09-24 feat(photo-ui/photo-engine)：批量操作整条链路接线 + 删除可撤销 + 一批 P3 打磨（todo #13/#14/#17/#1）**：
  起因是用户要求「把 `docs/todo.md` 里没做完的挨个做完」，做 #13.1/#13.2 时**发现条目本身写轻了**：
  GPUI 版左栏「复制到目录 / 移动到目录」弹完确认框**什么都不做**、批量重命名**连入口都没有**，
  而 `op_journal` 全仓从未 `record`——Ctrl+Z 永远回答「没有可撤销的批量操作」（手册承诺的撤销从未生效）。
  引擎侧 `batch_ops::execute` / `ops::rename_captures_templated` 早已就绪并带单测，又是「链路断在 UI」。
  **做法**：① **引擎**——`ops::delete_file_to_trash` 删除后回查回收站条目（`locate_trashed`：删除前后
  `os_limited::list()` 差集 + canonical 原路径匹配）→ 新 `undo::TrashedItem` / `UndoOp::Trash`，
  `restore_from_trash` 走 freedesktop/Windows 回收站 API 真恢复（macOS 报可读原因，不留半吊子）；
  `batch_ops::execute_journaled` 逐文件执行并产出撤销记录（旧 `execute` 保留为薄包装）；
  `ops::rename_captures_templated_journaled` 同理（同名不改名不记日志）。② **UI**——`engine_ops`
  新增 `start_batch_op` / `start_batch_rename`（重扫取作用域 → 后台执行 → 记 journal → 重扫）、
  `release_recognizer`、`pick_batch_target_dir`；Delete 键改为先弹 `ActiveDialog::DeleteConfirm`；
  新增 `Rename` 弹窗（模板 + 实时预览，走 `model/export` 同款纯逻辑）；Ctrl+Z 报成功/跳过原因、
  回收站恢复单独播报；左栏批量面板加 **常驻结果行**（状态栏那条会被随后的「扫描完成…」顶掉，
  用户看不到「Ctrl+Z 可撤销」）。③ **#13.1 逃生门**——无筛选时按钮仍默认禁用，多一个「我确认，
  对全目录 N 项执行」；**解锁状态任何筛选变化自动收回**（`recompute_pipeline`）。④ **#13.5**——
  `CaptureMeta` 新增 `failure_stage`/`candidates`（domain，Top-3），信息栏显示失败原因中文与
  「最接近：A 61.5% · B 55.0%」，多主体行改「相似度 68.3%」。⑤ **#14.7** 导入目标目录记忆
  （`AppConfig.import_dir`）。⑥ **#1 遗留** 导出预设新建/保存/删除（`model/export.rs` 的
  `preset_from_draft`/`preset_index_for_draft` + 弹窗按钮 + 单元测试）。⑦ **#17** 设置页
  「释放识别器」按钮。⑧ **构建资源**——`.cargo/config.toml` 加 `[build] jobs = 8` 与
  `rustc-wrapper = scripts/nice-rustc.sh`（rustc 及其派生的链接器降到 nice 19 / ionice 最低档）。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿
  （domain 35→**38**、config 18→**19**、engine 191→**199**、photo-ui 81→**85**）；
  新增无头冒烟 **`batch_ops_smoke` 25 项 ALL PASS**（含「确认后进回收站 → Ctrl+Z 真恢复」、
  移动/复制/重命名各自撤销）；`lease_smoke` 15 项、`export_smoke` 27 项回归全过。
  **顺带核实**：#14.6「面板宽度双轨」在 GPUI 版**不成立**（宽度只在 `AppConfig`，无第二条本地存储轨）；
  #13.3/#13.4 的「左栏镜头/物种多选下拉」「右键菜单」在 GPUI 版**根本没有这两个控件**（Tauri 版条目），
  要做等于新建功能，已在 todo 里标注。
  **冒烟里踩的坑（留给以后）**：① 撤销/批量操作后会 defer 一次重扫，「等 `!is_scanning`」可能在重扫
  **开始之前**就通过（`display_order` 还是旧的/空的）→ 断言必须等「扫描结束 **且** 可见集恢复到 N 张」；
  ② 批量操作的结果消息会被收尾重扫的「扫描完成，共 N 张」覆盖，所以断言/展示都改用常驻字段。

- **2026-09-24 feat(photo-ui)：框选识别加 Shift 快捷键 —— 按住 Shift + 左键直接拖框，视口左上角常驻文字提示**：
  用户要求「给画框自定义识别加一个 shift 快捷键，按住 shift，然后左键拖动画框，在界面上用文字提示」。
  以前只有工具条那个 icon-only 的「框选」toggle（发现漏检 → 先找到按钮 → 开模式 → 再拖框），本次把
  **Shift 这条捷径**接上，并把这条捷径**写在界面上**（不再只藏在 tooltip 里）。
  **做法**：① 新增纯逻辑模块 `crates/photo-ui/src/model/region.rs`——`starts_region_drag(region_select, shift_held)`
  = 二者任一即进入画框，`region_hint_text(...)` 出三态文案（常驻 / 按住 Shift / toggle 已开启）；
  ② `views/preview.rs`：`on_mouse_down` 用 `MouseDownEvent::modifiers.shift` 判定，**拖拽模式在按下那一刻定死**，
  `on_mouse_up` 只看 `region_drag_start.is_some()`（原来的 `if state.region_select` 会让「Shift 画框、松手前先放掉 Shift」
  掉进平移分支——框画了却不识别）；③ 视口左上角加常驻文字胶囊（warning 色 + 十字光标随态切换）；
  ④ `on_modifiers_changed` + 鼠标事件自带修饰符双通道更新 Shift 态；⑤ 工具条按钮 tooltip 补「也可按住 Shift + 左键直接拖框」。
  **为什么双通道**：GPUI X11 后端的 `ModifiersChanged` 只在 `XkbStateNotify` 且**该窗口有键盘焦点**时投递
  （`client.rs` 里 `keyboard_focused_window?`）——无 WM 的 Xvfb 下窗口从来没焦点，这个事件根本不来；鼠标事件
  自身带 modifiers，所以「移动指针」也能把提示与光标切过来（顺带这也解释了为什么冒烟里 Shift 提示不动过）。
  **验证（真实鼠标注入，不只看单测）**：`cargo check --workspace --all-targets` 0 warning；`cargo test -p photo-ui`
  81→**83**（新增 `test_starts_region_drag_accepts_toggle_or_shift`、`test_region_hint_text_mentions_shift_and_active_mode`）。
  再用 ctypes 调 `libXtst` 在 Xvfb :79 里注入真实键鼠：截图目检到常驻胶囊「按住 Shift + 左键拖拽，框选识别补充主体」；
  按住 Shift 并移动指针后，**像素差异正好落在提示胶囊区域 (372,188)-(575,213)**、文字变成 warning 「已按住 Shift：左键拖拽即可框选识别」，
  松开 Shift 后与常驻态逐像素相同；**在 toggle 关闭状态下** Shift+左键拖 (600,400)→(800,550)，拖拽中截图与起始截图的
  **像素差异 bbox 正好 (600,400,800,550)**（框 1:1 跟随光标），松手后日志 `进入框选识别: e2e_0`、信息栏「已识别 血色脊茧蜂 66.1%」、
  状态栏「框选识别：血色脊茧蜂（已作为新主体加入，共 1 个主体）」——整条链路（Shift → 画框 → 松开 → 识别 → 追加主体）跑通。
  **踩坑**：`pkill -f 'Xvfb :79'` 会**匹配到执行命令的那个 bash 自己**（`bash -c` 的 cmdline 里含这个字符串）——它把自己杀了，
  表现是「exit null、stdout 空」；验证环境里改用 `pkill -x Xvfb` / `pkill -x ftpt`。**遗留**：无 WM 环境下 `ModifiersChanged` 不投递已如上兜底；
  手册 §9.6 的表格与「框选」段落已同步（含提示胶囊三态与「按下定死」这条语义）。

- **2026-09-23 feat(识别资产)：家犬/家猪口径修正 —— 用文本塔分犬与狼失败，改用中文名口径**（`docs/todo.md` #7 续 · `cdf82e1`）：
  用户要求「家犬重新算一下」。先把事实查清楚：**上游标签空间里根本没有独立的家犬条目**——犬的存在
  `Canis lupus` 这一列里，而该列的上游英文俗名就是 **`Domestic Dog`**（`txt_emb_bioclip-2.json` 第 354571 条；
  猪同理：`Sus scrofa` 俗名 `Pig`）。所以“狗照命中狼”从来不是“没算家犬向量”，而是**这一列本来就是狗味的，
  只是我们的中文名按学名显示成了「狼」**（本仓显示名完全跟学名走，从不看上游俗名）。
  **我确实按上游配方算了一列**：从 `hf-mirror` 拿下 BioCLIP 2 的完整 open_clip 检查点（`open_clip_model.safetensors`
  1.71 GB，`~/.cache/huggingface`），用上游 `TreeOfLife-toolbox/processing/scripts/make_txt_embedding.py`
  的逐字配方（`an image of <七级路径> with common name <俗名>.` + L2 归一化）另算了
  `Canis lupus familiaris`（家犬）与 `Canis lupus`（Gray Wolf）两列，并用 `replaces` 顶掉旧列。
  **结果被数据否决**：① 同配方重算已有列的自检保真度只有 **cos mean 0.9736 / p10 0.960**（少数条目 0.90）；
  ② 8 张真狗照（dog.ceo 临时下载，仅本地验证、未入库）上两个文本列**互有胜负、差 ≤1.5 分**（家犬 3 / 平 1 / 狼 4）。
  要区分的差距（≤1.5 分）**小于重算带来的保真度噪声**，所以“用文本塔把狗从狼里分出来”在这套空间里做不到。
  **最终做法**：删掉另算的两列，只把这一列的中文名定成「**家犬（狼）**」「**家猪（野猪）**」（走 `domestic_exotic.txt` 的中文名覆盖，不动列）。
  8 张狗照：旧包 7/8 显示「狼」→ 新包 7/8 显示「家犬（狼）」（剩 1 张松狮新旧都判川金丝猴）。
  **顺带**：`--computed` 通路留下了，把 3 个「名字在但没 embedding」的类补上——马铃薯/葡萄/侧柏
  （列号 > 851,968 落在全零填充区）；虎尾兰改用现行名 `Dracaena trifasciata` 就能切到真列。
  包 93,480 → **93,484 类**（93,481 来自标签空间 + 3 文本塔另算）。新增工具 `bioclip_demo/data/compute_text_embedding.py`
  （带配方自检，不给“必须≈1.0”的假门限，只拦均值 < 0.95 这种真错）+ `data/computed_taxa.json`。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿；`recognize_smoke` 5/5、
  `region_smoke` 16/16（新包下装配/常驻/框选全过）；三宝鸟 73.8%、家猫 70.4% 无回归。
  **踩到的坑**（留给以后）：① 用 `hf-hub:` 加载时走 `HF_ENDPOINT=https://hf-mirror.com` + `HF_HUB_DISABLE_XET=1`；
  ② 抽样自检要避开尾部 15,487 个全零填充列，否则 min=0 会把均值拖低、误判成配方错了；
  ③ 别把「自检必须 ≈1.0」当门限——上游 json 的俗名与生成 embedding 时的俗名并非逐条一致。

- **2026-09-23 feat(识别资产)：名录包补「家养/外来」名单——拍猫不再被强行判成云猫**（`docs/todo.md` #7 · `9a70423`）：
  **现象（open-questions §2 记了很久）**：中国包是**硬地理先验**，CoL China 里没有家养种（家猫 `Felis catus`、
  家牛 `Bos taurus`、家水牛 `Bubalus bubalis`、绵羊/山羊/马/驴都不在），而 TreeOfLife 标签空间里有它们的 embedding——
  于是拍一只家猫只能往中国野生猫科上挤。**实测（本次先取旧包做对照）**：两张真猫图旧包都给
  **云猫 `Pardofelis marmorata` 67.6% / 64.5%**，修后给 **家猫 `Felis catus` 69.5% / 70.4%**。
  **做法（不写一行 Rust）**：包构建器 `bioclip_demo/data/build_taxon_pack.py` 加 `--extra FILE`（按**学名精确**补收，
  可带 `<TAB>中文名` 补缺/纠正），名单放 `bioclip_demo/data/domestic_exotic.txt`（27 个学名：家畜家禽 / 宠物 /
  城市常见 / 栽培作物园艺花卉），重生成 `data/taxon/` → 93,452 → **93,480 类**、目录 293→301MB。
  中文名同步补上：`Ovis aries`→绵羊、`Capra hircus`→山羊、`Equus caballus`→马、`Equus asinus`→驴（全局表里都没有），
  并把 `Meleagris gallopavo` 从「吐綬雞」纠成「火鸡」、`Serinus canaria` 纠成「金丝雀」——机制就是名单里可带中文名覆盖。
  **进不来的已写进名单注释**（不猜不编）：家犬（标签空间里根本没有 `Canis lupus familiaris`，只有 `Canis lupus` 狼）、
  `Sansevieria trifasciata`（虎尾兰，同样没有）、`Solanum tuberosum`/`Vitis vinifera`/`Platycladus orientalis`
  （名字在、但列号 > 851,968 落在**全零填充区**、无 embedding）——这三条最初被我的探测脚本误判为「可加」，
  是构建器跑完报 `not_in_pack` 才发现的；`VERSION.extra` 现在记 `requested/matched/not_in_pack/zh_overrides`。
  **验证**：同两张猫图的旧包/新包对照（见上）；鸟照无回归——`三宝鸟.png` 新包仍是 `三宝鸟 Eurystomus orientalis 73.8%`
  且 bbox 完全一致（只有类别下标整体位移）；`cargo check --workspace --all-targets` 0 warning。
  **旧包没删**：留在 `bioclip_demo/class_emb/cn_pack/`（`data/taxon/` 里那批是它的硬链接，已断开重写，对照随时可重跑）。
  **局限**：家犬仍无解（需要 BioCLIP 文本塔重算 embedding，未验证过），狗照大概会落到狼或相似犬科；
  境外物种/动物园动物仍会被归到相近的中国物种——设置页「离线物种标签包」的说明与 open-questions §2 都写明了。

- **2026-09-23 chore(发布)：补 `NOTICE` + 修 `scripts/package.ps1`（此前根本不拷 `data/taxon/`）——顺手查出 AGPL 阻塞项**（`docs/todo.md` #15 · `60b1a57` + AGPL 边界 `a8e506b`）：
  ① **新增仓库根 `NOTICE`**（README「许可」指向它）：逐项列随包分发的第三方资产与许可——BioCLIP 2 = **MIT**（要求保留版权声明，附 Zenodo `10.5281/zenodo.15644363` 引用）、TreeOfLife-200M = **CC0-1.0**（数据集卡片声明底层图片/文本混有多种 CC 许可，逐条许可见数据集内 license 字段；本程序只用**标签文本**的 embedding，不含图片）、Catalogue of Life China 年度名录 = **CC BY**（要求署名，`bird_catalog.db` 同源）、onnxruntime (MIT) / DirectML / ExifTool (Perl Artistic/GPL) / LibRaw (LGPL-2.1/CDDL)。许可与版本都是现查现引的（HF 模型卡 `license: mit`、数据集卡 `license: cc0-1.0`、CoL 年度清单在 ChecklistBank 上的 `license: cc by`、Ultralytics 仓库 LICENSE）。
  **⚠️ 核定中查出的新问题（已定，非阻塞）**：`models/org_det.onnx`（ADR 0010 换上的通用检测器）基于 **Ultralytics YOLOE-26s-seg**，而 Ultralytics 代码/权重是 **AGPL-3.0**（README 原文：AGPL-3.0 或申请 Enterprise License）。**更正一下我自己的说法**：当时写成「发布前唯一的合规阻塞项」并归到「闭源分发才有问题」——不确切。**AGPL 是 copyleft，不是「非商业」限制，本仓不收费并不豁免它**；它真正要求的是分发时① 整个组合作品按 AGPL-3.0 授权、② 提供完整对应源码、③ 附许可文本。本仓代码公开且不收费，三条本就满足，所以取定：**含 org_det.onnx 的发布包整体按 AGPL-3.0 分发，仓库自身文件仍 MIT**（MIT 可被并入 AGPL 作品），已新增 `LICENSE-AGPL-3.0.txt`（GNU 原文）并由 `package.ps1` 随包收集；唯一实质影响是别人不能把你这份代码连同该权重搬进闭源产品。要彻底避开就换许可宽松的检测模型（Apache-2.0 家系的 RT-DETR / YOLOX 类），要简单就把整仓改 AGPL。
  ② **`scripts/package.ps1`（真 bug）**：原来只拷 `models/*.onnx` 与 `data/bird_catalog.db`——**`data/taxon/` 根本没进包**（识别器会在 `data_root()/data/taxon/` 找不到资产直接报 `ModelLoad`），本次加进必需资产 + 四个必需文件 + `VERSION` 的 `schema`/`dim`/`labels` 字段校验，并把 `NOTICE` / `LICENSE` / `LICENSE-AGPL-3.0.txt` 随包。zip 环节从 `Compress-Archive` 换成系统自带 bsdtar（`tar -a -c -f`）：理由① 前者对 2GB+ 有已知上限，② 包里的 `.onnx`/`.npy` 接近随机字节，deflate 基本压不动、只在浪费时间；加了 **bsdtar 身份校验**（`tar --version` 必须含 bsdtar）——PATH 前面若是 Git/MSYS 的 GNU tar，`-a` 不认 zip 会**静默产出 tar 文件**，宁可直接报错；调用改为 `Push-Location dist` 后用相对路径，避开 tar 对 `C:\` 盘符参数的处理差异。
  **验证与局限**：`cargo test` / `cargo check --workspace --all-targets` 仍全绿（本次不动 Rust）；`data/taxon/VERSION` 确含 `schema:1/dim:768/labels:93452`；bsdtar 命令形状在本地核过；但**开发机是 Linux、没有 pwsh，`package.ps1` 没法端到端跑**——这点已写进 todo 的「未验证部分」，别把它当已验证。

- **2026-09-23 feat(photo-ui/photo-domain)：语义收敛 —— 识别卡改「相似度 + top1−top2 间隔」、中文名缺失回落「属中文名 + 学名」**（`docs/todo.md` #5 / #6，Batch 4 · `9ec8a08`）：两件拍板后一直挂着的小事。
  ① **不再叫「置信度」**：BioCLIP 的 confidence 是**余弦相似度 × 100**，实测 top-1 落在 65–79 窄带、**跨物种不可比**（0.75 对鸟算高，对植物算什么不知道），叫「置信度」会被当成 softmax 概率用。信息栏从裸百分数改为 **`相似度 68.3% · 间隔 12.1`**（手册 §9.7 同步）；**不上硬拒识阈值**（实测纯噪声图 0.711 > 真实照片最小值 0.645，没有干净阈值），改用**相对判据**：`photo_domain::gap_to_runner_up(top1, candidates)` = top1 − top2（`candidates` 在 classifier 里已 `skip(1)`，首位就是第二名——这条口径写进了函数文档，改动前先核对过 `bioclip.rs`），落成 `CaptureMeta.taxon_gap`，和相似度同处展示。
  ② **中文名三级回落带上学名**：`TaxonMatch::display_name()` 从「有中文名就用、否则学名」改成按 `cn_level` 分口径——种级直接用；**只有属/科级（种级缺失）→ 「属中文名 + 学名」**（`粉褶蕈属 Entoloma nitidum`，单看属名会被当成种名）；三级都没有才只显示学名。与 bioclip_demo `data/README.md` 的 UX 一致（该文件原话：「这是这类应用正确的 UX，不是缺陷」）。返回值 `&str → String`（要拼接），6 个调用点、3 个测试字面量同步。
  **验证（先加测试再改）**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（domain 35→**37**：新增 `test_display_name_falls_back_by_cn_level` 种/属/科/缺四档、`test_gap_to_runner_up` 含空候选/无 Top-1 边界；photo-ui 81 不变但补了「回退主体的间隔也要带回」断言——顶层无结论时别只回填相似度）。
  **顺带记录**：手册 §9.7 写的「失败阶段中文 + 最接近候选」仍未接线（改了手册时发现并标注，避免下次再当成已实现）；信息栏的多主体行仍只显示百分数。

- **2026-09-23 fix(photo-ui/photo-domain)：框选识别成功、状态栏也报了物种，但信息栏/结果栏显示「无记录」**：用户截图报「框选到了，识别出来了，但是你的结果栏为啥不给我显示」——信息栏右上角是绿色的「已识别」，下面却是「无记录」。**根因（数据形状，不是刷新问题）**：照片此前有一条 `Unrecognized` 记录（顶层 `taxon` 为 NULL、`subjects` 为空数组），框选走的 `Recognition::append_subject` 在「旧数据兜底」分支里只在 `self.taxon.is_some()` 时才把顶层物化为 subject 0（[domain.rs:876](/crates/photo-domain/src/domain.rs#L876)）——旧记录没结论，于是**只把新主体 push 进 subjects，顶层 taxon 永远保持 None**；而 `apply_region_recognition` 之后状态被重聚合为 `Confirmed`。展示层（信息栏 / 网格 / 幻灯片）只读 `CaptureMeta.taxon_name`，且「另有 N 个主体」列表要 `subjects.len() > 1` 才显示（此时恰好只有 1 个）——于是「已识别 + 无记录」，**而且重启/重扫也一样**（库里那行的顶层字段就是 NULL）。
  **修法（两层，各治一半）**：① **photo-domain**：`append_subject` 追加后把顶层字段（`taxon`/`class_index`/`confidence`/`bbox`/`candidates`）**同步为 subjects[0]**——这正是文档承诺的「顶层恒 = 主主体」；旧记录无结论时 subjects[0] 就是刚追加的框选主体，顶层必须跟着它（新写下的数据从此正确）。② **photo-ui**：`enrich_meta_recognition` 在**主主体没有结论时回退到第一个有结论的主体**（取它的 `display_name()` 与置信度）——这覆盖两类：**已经写坏的存量行**（顶层 NULL + subjects 里有结论，没法靠改代码追溯），以及「主主体失败、其他主体有结论」的多主体照片。**语义取舍**：回退时主行显示的是「本图的某个有结论主体」而非严格的主主体，配上下方的主体列表可辨；主主体有结论时口径不变。
  **验证（先红后绿）**：两个回归测试精确复现——`test_append_subject_into_conclusionless_record_syncs_top_level`（断言顶层 latin 必须同步，修复前 `left: None / right: Some("Padda oryzivora")`；params domain 34→**35**）、`test_enrich_meta_recognition_falls_back_to_concluded_subject`（photo-ui 80→**81**）。`region_smoke` 11→**16 项**，把用户场景端到端钉住：把 reg_0 打回 `Unrecognized` 旧记录形状 → 再框选一次 → 断言**内存摘要显示物种**（实测 `Some("血色脊茧蜂")`）、状态 Confirmed、落库顶层同步为 subjects[0]；另造一条**存量坏数据**（顶层 NULL + subjects 有结论）→ 重扫 → 断言仍显示 `Padda oryzivora 68.3%`（修显示层兜底）。`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿；`lease` / `stats` / `export` / `grid_scroll` / `filter_bar` / `adjust` / `duplicates` / `region` 冒烟全过。**遗留**：存量坏数据的**落库行**没做数据修复（不需要：显示层兜底已覆盖，且修复需要解析 subjects JSON）；主主体失败时主行展示的是回退主体（如上取舍）。
- **2026-09-23 fix(photo-ui)：框选识别的框与鼠标位置对不上（坐标口径 bug）**：用户报「按住 shift 画框的时候鼠标位置和框的位置不在一个地方」。**根因**：GPUI 鼠标事件给的是**窗口坐标**（gpui 源码原文 “The position of the mouse on the window”），而橙色框选叠加层是图片显示 div 的绝对定位子节点、按**该 div 的坐标系**绘制。中间少了「图片显示 div 在窗口里的原点」（≈313,80：左活动栏 48 + 左停靠区 265、标题栏 36 + 顶栏 44），于是框整体偏到右下。第一版修法是用「视口 `on_prepaint` 的 bounds.origin」补一层减法——但那是**多一个假设**（视口原点必须是窗口坐标、图片偏移必须与渲染一致）；最终改成**锚在同一个元素上**（去掉所有中间量）：给图片显示 div 自己挂 `on_prepaint` 存 `preview_image_rect = (x, y, w, h)`（窗口坐标），`region_bbox_from_drag(start_window, end_window, image_rect)` 直接按 `(鼠标 - rect.origin) / rect.size` 归一化——由构造保证与叠加层同坐标系，缩放/平移/侧栏宽度变化都自动跟随。
  **验证（这次是真实注入鼠标，不只看单测）**：`region_bbox_from_drag` 加回归测试（photo-ui 79→**80**，含「窗口坐标口径 vs 旧 bug 口径必须明显不同」）；再用 XTest（ctypes 调 `libXtst`）把真实鼠标注入 Xvfb 里的应用——点开预览 → 点工具条「框选」→ 拖框，**截两张图求像素差异区域的 bbox**：正向拖 `200x150+700+400`，屏幕差异正好 `200x150+700+400`；反向拖 `180x180+820+520`，差异正好 `180x180+820+520`（框 1:1 跟随光标）；松手后状态栏「框选识别：大紫胸鹦鹉（已作为新主体加入，共 14 个主体）」→ 整条链路（画框 → 识别 → 追加主体）在真实鼠标下跑通。
  **踩坑（留给以后）**：① 跑真实二进制做 Xvfb 实测时必须 `env -u WAYLAND_DISPLAY`——`WAYLAND_DISPLAY` 非空时 GPUI 走 Wayland，`DISPLAY=:78` 会被忽略，**窗口会落到用户真实桌面**（第一次就撞上了，还在用户桌面上留了个野窗口）；冒烟之所以没这问题是因为它们都调 `prepare_headless_smoke()`。② 「用户报还是不对」先查**二进制/进程是否为旧构建**：当时 `target/debug/ftpt` 是前一天的（09-22 18:41），源码修复是次日 09:33——运行中的实例不会自动吃新代码，改完必须 rebuild + 重启。
- **2026-09-22 fix(photo-engine/photo-ui)：空文件不再让 LibRaw 报 I/O error，扫描收尾汇总一次**：用户贴出运行日志里的 `LibRaw error -100009: Input/output error`（`P1082852.RW2`）。**根因调查**：该文件磁盘上就是 **0 字节**（`stat` 大小 0、`file` 报 empty、`dd` 读 0 字节），而配对 `P1082852.JPG` 完好（18MB）——`-100009` 只是 LibRaw 对「无内容可读」的通用说法，不是驱动或程序故障；日志回溯到 **2026-09-18** 就已存在（当天 49 次、09-19 13 次、今天 1 次，全是同一个文件），**与本次改动无关**（同一次启动里 folder_db 的 7→10 migration 正常跑完）。改动（用户选的「空文件早判 + WARN + 扫描汇总」）：① 新增 `ThumbnailError::EmptyFile`（文案「源文件为空（0 字节），可能是复制或传输中断」）+ `ensure_non_empty(path, known_size)`；② 在 `get_or_generate` / `get_or_generate_embedded` / `decode_raw_impl` / `decode_raw_embedded_thumb` / `decode_raw_full` / `decode_raw16_with_options` 入口早判 → **不进 LibRaw / image 解码器**，日志 WARN 而不再每轮 ERROR；③ 缩略图管线（`start_thumb_pipeline`）统计失败数 + 前 3 个样例（文件名：原因），收尾 `warn!` 一次并在状态栏报「N 张无法生成缩略图（空文件或损坏），已跳过」（取消不计入失败）。**注意**：失败结果**仍然不落缓存**（瞬时读错误可恢复），只是「空文件」这一确定性条件不再走解码器。
  **验证**：先写失败测试再实现（`test_empty_raw_file_reports_empty` / `test_empty_jpeg_reports_empty`，覆盖 `file_size` 已知与现场 stat 两条分支）；`cargo test` 全绿（engine 189→**191**）；`duplicates_smoke` 21→**25 项**（新增：空文件仍进扫描结果=11 张 / 不卡缩略图管线 / 收尾汇总文案「2 张无法生成缩略图（空文件或损坏），已跳过」/ 空文件存在时检测仍收尾且分组不变）；`lease` / `stats` / `export` / `grid_scroll` / `filter_bar` / `adjust` 冒烟回归全过。**遗留**：数据侧那个 0 字节 RW2 仍在（RAW 内容已丢、JPG 完好，建议从备份找回或清理）；按用户选择**没做**网格「损坏」徽标。
- **2026-09-22 feat(photo-ui)：重复/相似照片检测接线（`docs/todo.md` #2 / #1b）**：引擎侧 `photo-engine/src/phash.rs`（2026-08-30 起就有 dHash / 汉明距离 / 贪心聚类 + 9 个单测，还做了「命中缩略图缓存则零解码」）**全仓 0 调用方**，而左栏入口打开的 `duplicates_dialog.rs` 是**纯占位**——`_state`/`_window` 两个参数都不用，点「开始检测当前目录」只 `set_status_message("正在进行相似照片检测...")` 就关窗（与 #1 导出按钮同一种「谎报成功」）。本次纯接线 + 补弹窗，同时把「同 stem 多格式」这类假重复挡在作用域外。
  ① **引擎**：`phash::compute_hashes` 加 `should_cancel` 参数——取消返回 `Ok(None)`，**不返回半份结果**（残缺分组比没有更糟，调用方据此不落库）；`folder_db` 新增 **`duplicates` 表**（migration 10：`rel_path` 主键 + `group_index`/`keeper`/`threshold`/`computed_at`）与 `replace_duplicates`（整体替换，重跑即覆盖）/ `load_duplicates`（组序 + keeper 优先，**顺手清磁盘上已不存在的幽灵行**）/ `clear_duplicates`。
  ② **UI 纯逻辑**（新增 `model/duplicates.rs`）：`duplicate_scope` = 当前目录全部照片，**剔除同 stem 多格式组**——本仓库的堆叠语义把同 stem 的 JPEG/RAW 当「同一画面多格式」（`model/stacks.rs` 的 ByFileName），它们的 dHash 天然几乎相同，参与检测只会每张都凑出一组假重复；`group_views`（组内首张 = 保留锚点）、`summarize`、`to_rel_groups`/`to_full_groups`（落库键互转，不在目录下的路径整组丢弃）。
  ③ **引擎桥**：`engine_ops::start_duplicates`（前台取作用域 + 阈值快照 → 后台逐张 dHash + 聚类 → 200ms 进度 → 落内存 + 落 `folder_db`；检测途中切目录按「目录已变」丢弃结果）+ `delete_duplicate_extras`（复用 `delete_paths`：回收站 + 重扫）。
  ④ **弹窗**（`views/dialogs/duplicates_dialog.rs` 从占位改真件）：阈值档位 6/8/10/12/16（手册 §9.10 档位，默认 10）+ 进度条 + 取消 + 汇总行（组数 / 多余张数 / 阈值 / 时间）+ 分组卡片（组内缩略图取已生成缓存，首张带「保留」徽标）+ 两个动作：**「其余标 Rejected」**（非破坏性，手册原始规格，`set_flag_for_paths` 同步 folder_db 的 xmp）与 **「保留首张，其余移入回收站」**（二次确认后 `delete_paths`）。
  ⑤ **入口 / 状态**：左栏入口改走 `open_duplicates_dialog`（先把落库结果读回来，重启免重算）；`Esc` 关窗时若检测进行中顺手取消（否则弹窗没了、用户再没有取消入口）；状态栏加重复检测分支（进度 + 取消），`handle_escape` 的弹窗优先级链保持不变。
  **阈值标定（todo #2 第 ④ 条）**：新增工具 `cargo run -p photo-engine --example dup_calibrate -- <目录>`（最近邻距离直方图 + 各阈值分组统计 + 距离最小对样例，`--groups <阈值>` 打组明细）。在 654 张真实鸟照上量得：最近邻距离 0-7 段 54 张 / 8-11 段 39 / 12-15 段 157 / **16-19 段 330（无关照片主峰）** / 20+ 段 74 → 两峰之间**没有干净低谷**；阈值 10 得 30 组 / 75 张入组 / 最大组 8。人工核对：真重复（`- 副本`、`_1`、`已增强-降噪` 与原图同画面）**全部命中**，但也出现**同构图连拍串链**（最大组 8 张横跨两年）——结论：默认 10 可留，但「其余」的默认动作**必须显式确认、不能自动删**（实现即如此，并另给非破坏性的标 Rejected）。**方法**：这条也解释了为什么冒烟素材用「直接构造 dHash 位模式」的合成图——自然感素材（渐变 + 亮块）彼此距离只有个位数，根本造不出互不相关的对照组。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（photo-engine 185→**189**：phash 取消 1 + duplicates 表读写 3；photo-ui 74→**79**：`model/duplicates` 5）；新增无头冒烟 **`duplicates_smoke` 21 项**全过（入口开窗 / 作用域 8 张 / 2 组各 2 张 / 无关照片不误报 / keeper = 路径首张 / 落库阈值 + keeper + 时间 / 标 Rejected 不动文件且同步 xmp / 重开弹窗读回落库结果 / 同 stem 多格式被排除 / 渲染多帧不 panic）；Xvfb 截图目检到阈值 chips、汇总行「2 组 · 2 张多余 · 阈值 10 · 2026-09-22 18:26:20」与两张分组卡片；`lease_smoke` / `stats_smoke` / `export_smoke` / `grid_scroll_smoke` / `filter_bar_smoke` / `adjust_smoke` 回归全过。**遗留**：① 分组是贪心锚点单链聚类，同构图连拍会串成大组（要更准见 todo #16 的多框交叉验证思路）；② 结果按目录落库、不跨目录共享；③ 递归扫描模式的子目录照片不参与（扫描器单层）。
- **2026-09-22 feat(photo-ui)：eBird 记录导出入口（`docs/todo.md` #9 / 手册 §10.6「导出记录 → CSV」）**：引擎侧 `export_ebird::{build_rows, write_csv}` 早已就绪并带单测，但 `crates/photo-ui/` **0 引用**——整个 eBird 导出连入口都没有（与 #1 同属「链路断在 UI」）。① **入口**：统计页顶栏「导出记录 (CSV)」（手册规定的位置），`engine_ops::start_ebird_export` 走「前台取快照 → 后台干活 → 前台报结果」：目标目录复用 #1 记住的 `AppConfig.export_dir`（无则 `<当前目录>/exports`），文件名 `ebird_YYYYMMDD.csv`（同日重复导出走 `_1` 去重，不覆盖），后台跑 `build_rows`（读 folder_db 汇总 物种×日期）+ `write_csv`（UTF-8 BOM + RFC 4180），状态栏报「已导出观鸟记录 N 条 → 路径」。② **门控**：新增纯逻辑 `model/ebird.rs::ebird_candidates`（Confirmed/NeedsReview 且带物种名，与引擎计入口径一致），按钮在有候选时才可点。
  **为什么门控不是「按类群」**：`recognition` 表**不持久化类群**（七级分类 `ranks` 见 #11，已暂缓），UI 无法可靠区分鸟与非鸟；所以退一步按「有物种结论」放行，tooltip 与 `docs/open-questions.md` §7 都写明「引擎汇总全部有结论的物种，非鸟记录请自行剔除」。**要真按类群门控，前置是把类群/`ranks` 落库**（与 #10 / #11 合并做一次 migration）——这条已同步进 open-questions 供拍板。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（photo-ui 72→74，新增 2 个门控单测）；`export_smoke` 21 → **27 项**全过（造识别记录（内存摘要 + folder_db）→ 门控放行 1 张 → CSV 落盘在导出目录 / 带 BOM + 表头 / 物种聚合行 `大嘴乌鸦,Corvus macrorhynchos,1,2026-09-22,,,` / 状态栏文案）；`lease_smoke` 15 / `adjust_smoke` 16 / `grid_scroll_smoke` 4 / `filter_bar_smoke` 8 / `stats_smoke` 15 回归全过。**遗留**：类群门控待拍板；导出作用域 = 当前目录（引擎契约），统计页跨文件夹的全局记录暂不支持导出。
- **2026-09-22 fix(photo-ui)：列表/胶片条滚动条补全（公用 `scroll_area`）+ 全局索引日期回写（`docs/todo.md` #3 / #4 / #12）**：三件便宜但用户能直接看到的活。① **#4 列表滚动条**：统计页左栏物种榜 / 右栏照片网格 / 导入弹窗内容此前都是裸 `overflow_y_scroll()`（能滚但看不见滚动条）；新增 `crates/photo-ui/src/views/scroll_area.rs`（`scroll_area_v` / `scroll_area_h`：`relative` 容器 + `track_scroll` 到 `AppState` 的 4 个 `ScrollHandle` + `Scrollbar` 叠层），四处复用。② **#3 胶片条横向滚动条**：同一模块的横向版，内容宽 = n × 96 + (n−1) × 6 + padding **显式撑宽**（flex 项默认被拉伸到容器宽，不给宽度滚动条长度为 0）。③ **#12 全局索引 `date_taken` 回写**：`start_scan` 在扫描那一刻就用 `meta.date_taken` 组索引行，此刻后台补提取还没跑 → 首次扫描 `global.db` 的 `first_date`/`last_date` 恒为 None，而 `species_stats()` 直接读它；新增 `engine_ops::rewrite_folder_index_dates`（只对本批补到日期、且有识别记录的照片按 rel_path 增量 upsert，REPLACE 语义其余列原样带回），由 `start_background_enrich` 在补提取完成后调用。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（photo-ui 70→72，新增「回写后 `first_date` 从 None 变为补到的日期」与「无识别记录 → 不新建索引行」）；`stats_smoke` 8 → **15 项**全过（物种榜 max_offset 850 / 照片网格 1531 / 写偏移跨帧保留 / 胶片条横向 862 / 导入弹窗视口 502）；`lease_smoke` 15 / `adjust_smoke` 16 / `grid_scroll_smoke` 4 / `filter_bar_smoke` 8 / `export_smoke` 21 回归全过。**踩坑**：内容不加 `flex_shrink_0` 时 `max_offset` 恒为 0（冒烟第一次跑出「视口高 446、可滚 0」），已写进「已知陷阱」。**另一处冒烟自身的问题**：统计页断言最初失败是因为上一步 `open_stats_photo` 会把视图切回网格（统计页句柄只在该视图渲染时更新），断言前需切回 Stats——**先怀疑断言、再怀疑代码**。**遗留**：`preview_full_smoke` 需传含 RAW 的目录参数，本次未跑（无参数时它自己跳过）；`species_stats().first_date` 目前 UI 未展示（回写是为将来展示与外部查询保持数据真实）。
- **2026-09-22 feat(photo-ui)：导出整条链路接线（把「只报成功」的假按钮换成真导出）**：`docs/todo.md` #1——导出弹窗以前点「开始导出」只 `set_status_message("已开始导出照片")` 就关窗，而且全仓**没有任何地方设 `ActiveDialog::Export`**（`app.rs` 只有渲染分支），弹窗连入口都没有；引擎侧 `convert::export_with_preset` / `export_adjusted` 早已就绪。① **入口**：新增 `Export` action + `Ctrl+E` + 顶栏「导出」按钮 + 左栏批量面板「导出...」（左栏那个刻意不受「必须存在激活筛选」限制——导出的未选口径就是全量）。② **参数**：目标目录（`InputState` + `rfd` 目录对话框）/ 长边档位 / JPEG 质量滑杆（1-100）/ 命名模板（实时预览第一张），草稿与选项表落进新的纯逻辑模块 `model/export.rs`。③ **执行**：`engine_ops::start_export` 与识别管线同构——前台取快照（目标集 = 选中 ∩ 筛选结果、未选 = 全量；模板渲染 + 输出名 `_1/_2` 去重；逐张读 `folder_db` 调整参数）→ 后台线程 `export_with_preset`（RAW 全尺寸 16-bit 解码）→ 前台 250ms 收结果推进度；状态栏加导出分支（细进度条 + 取消）。④ **诚实性**：逐文件失败原因进 `export_results` 并在弹窗展示，目标目录不可创建时当场报 `导出失败：无法创建目标目录 …（真实 OS 错误）`。⑤ 顺带把目标目录写回 `AppConfig.export_dir`（#14 导出侧一半；旧配置无此键 serde 静默忽略）。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（photo-ui 61→70，新增 `model/export` 9 例：草稿钳制 / 预设套用不动目标目录 / 目标集口径 / 选项表 / 同批与磁盘同名去重）；新增无头冒烟 `export_smoke` 21 项全过（真实 action 开窗 / 输入框→草稿 / 已选 1 张 vs 未选 5 张 / `{seq}` 补零 / 同 stem 去重 / 长边 600 / 质量 95 体积 263145 > 85 的 177547 / 原文件字节不变 / 配置记忆 / 目录不可创建报真实错误）——**其中「已选口径只导出 1 张」我最初写成「导出 5 张」而失败，暴露的是冒烟预期错（扫描完成后会自动选中第一张），不是代码错**；`lease_smoke` 15 / `grid_scroll_smoke` 4 / `filter_bar_smoke` 8 / `adjust_smoke` 16 回归全过。**遗留**：手册 §9.10 的预设「新建 / 保存 / 删除」未做（当前只能套用配置文件里的预设）；eBird 导出的入口归 `docs/todo.md` #9。
- **2026-09-22 chore(配置)：删除 `recognitionThreadCount`（实测并发识别无收益，不值得接线）**：这个配置项（默认 4、钳制 1-4、设置页有 1/2/4/8 档按钮、`AppConfig.recognition_thread_count`）自 Tauri 版起**从未接线**。按「先测再决定接不接」的原则，先量了它到底值不值——**release / 16 核**，单张 294ms、整程 CPU 只用 ~3.5/16 核（ORT 并没吃满机器）：4 worker × ORT 默认线程 **1.10–1.61x**（多次跑波动）/ 峰值 RSS 1340→1866MB；4 worker × 每 session `intra_op_threads=4`（按核数分摊，避免 64 线程挤 16 核）**1.10x** / 1439MB；4 worker × `intra_threads=1` **1.16x** / 2207MB；8 worker × `intra_threads=2` **1.01x** / **4189MB**。结论：**并发基本不提速**——整条链路由 ORT 主导，而 `ort::Session::run` 取 `&mut self`（单 session 无法并发），其内部本就并行；多 session 只是互相争抢同一批硬件，按核数分摊线程也不救。按字面语义实现等于「+0.5~2.8GB 内存换 1.0~1.6x」，故按 ADR 0010 删鸟眼锐度同一条理由**直接删掉**：`AppConfig.recognition_thread_count`（字段/default/serde 属性/`clamped()` 钳制）、设置页「批量识别并发线程数」整项、2 处单测断言。旧 `config.toml` 里的 `recognitionThreadCount` 键被 serde 静默忽略（无 `deny_unknown_fields`，同 ADR 0009 先例）。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（config 18 / domain 34 / engine 185+1 / recognize 27+1 / photo-ui 61）；全仓已无 `recognition_thread_count` / `recognitionThreadCount` / 「批量识别并发线程数」残留标识符。**方法**：接一个「看起来显然有用」的性能开关之前先量一把——这次量出来的答案是不值得做。
- **2026-09-22 perf(识别)：debug 下识别慢 4.2 倍的真凶是依赖 `matrixmultiply` 没开优化档**：上一条「识别器常驻」里我用 `region_smoke` 做 A/B，得出「给 `photo-recognize`/`ndarray` 加 debug `opt-level=3` 无收益，瓶颈在 ONNX Runtime 的 C 库」——**这个结论是错的**（A/B 本身没错：photo-recognize 单独确实只值 12%；错在没穷尽依赖就下了「瓶颈在别的运行时」的判断）。这次先采样定位：`perf` 在本环境不可用，改用 `gdb -batch -p <pid> -ex "thread apply all bt"` 连续 attach 十次、按 crate 聚合帧数——热点是 `matrixmultiply::sgemm_kernel::kernel_target_avx512`，即 BioCLIP 余弦检索 `rank()`（名录子集 93,452 类 × 768 维 ≈ 7,180 万次乘加）的 sgemm 内核：**该依赖在 debug 下 AVX512 内核完全没优化，从 ~2ms/图退化成秒级**。修法：根 `Cargo.toml` 的 `[profile.dev.package.*]` 补 **`matrixmultiply`** 与 **`photo-recognize`**，与既有 `image`/`photo-engine`/`jpeg-decoder`/`zune-*` 同一条理由。
  **实测**（debug，单实例，8 张均值）：基线 **2123ms/张** → 仅补 `matrixmultiply` **668ms** → 再补 `photo-recognize` **504ms**（**4.2x**；同机 release 294ms，即 debug 只比 release 慢 1.7x）。真实 UI 路径 `region_smoke`：框选识别热路径 **1.87s → 286ms（6.5x）**、首次（含装配）3.07s → 1.24s。**方法教训**：把结论从「这个 crate 开 opt-level 没用」升级成「瓶颈在别的运行时」之前，应当先采样定位，而不是靠一两次 A/B 推断。
- **2026-09-22 feat(统计页)：右栏照片网格（点物种看照片 + 点击跳转）**：补上统计页最后一块——左栏排行此前**不可点**、右栏是占位文案「选择左侧物种查看照片记录」。① **跨文件夹缩略图定位**（`image/mod.rs::cached_thumb_path_in_folder`）：缩略图缓存**按照片目录隔离**（`<目录>/.pt/thumbs/{hash}.jpg`）且缓存键含 path/size/file_size，所以不能拿当前目录的 `ImageManager` 查别的文件夹——按文件夹各建一个只读查询实例并缓存复用；只做「是否已就绪」定位，**不解码/不生成**（统计页不该为浏览付解码成本）；缺缩略图的显示占位文件名。② **状态**：`StatsPhoto{full_path, thumb_path, folder, rel_path}` + `stats_selected_species`/`stats_photos`/`stats_photo_total`/`pending_select_path` 四个字段。③ **数据层**（`engine_ops`）：`select_stats_species`（一次全局索引查询 + 至多 `STATS_PHOTO_LIMIT=240` 次 metadata/哈希，前台毫秒级）；`open_stats_photo` 同目录直接定位选中、跨目录先记 `pending_select_path` 再 `start_scan`；`start_scan` 完成改为「pending 优先、否则第一张」，**扫描失败清 pending**（避免悬挂目标导致下次扫描莫名选中）。④ **UI**（`views/stats.rs`）：左栏每行可点（选中态主色边框+淡底）、标题改「物种排行榜（点击查看照片）」；右栏改为「物种名 + N 条 + 跨 M 个文件夹」+ 缩略图网格（104px tile，hover 描边、tooltip 全路径、点击跳转）。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（photo-ui 60→61，新增跨文件夹缩略图定位用例——含「另一文件夹不会误用 A 的缓存目录」与「文件不存在 → None」）；新增无头冒烟 `stats_smoke` 8 项（**不需模型**：扫描+缩略图管线 / 全局索引写行 / 选中物种取记录 / 缩略图按各自目录 2/2 解析 / 统计视图渲染 / 点击跳转选中正确 / 清临时行）全过；Xvfb 截图目检到三卡（2 物种 / 4 记录 / 1 文件夹）、左栏选中高亮、右栏「长耳鸮 3 条 · 跨 1 个文件夹」+ 3 张缩略图；`lease_smoke` 15/15 回归。**遗留**：单物种列表上限 240 条（超出提示「仅显示前 N 条」）；缩略图未生成的照片显示占位（不在统计页触发解码生成）。
- **2026-09-22 perf(识别)：识别器常驻缓存（懒装配一次，批量/框选共用）**：修掉「每次框选识别都重装一遍模型」。① **photo-recognize**：`Classifier` trait 加 `Send` 超约束（唯一实现 `BioClipClassifier` 持有 ort `Session` + ndarray，均 Send；`CatalogDb` 的 rusqlite `Connection` 本就 Send），使 `Recognizer: Send` 可跨后台线程；补编译期断言单测 `test_recognizer_is_send`。② **photo-ui**：`AppState.recognizer: SharedRecognizer`（`Arc<parking_lot::Mutex<Option<Recognizer>>>`，`AppState::new` 初始化为 None = 未装配）；新增 `engine_ops::ensure_recognizer(slot, models_dir, catalog_db)`——已装配直接返回，否则装配并缓存（**失败不缓存**，下次重试）。③ **接线**：批量识别（`start_recognition`）与框选识别（`start_region_recognition`）都从 `state.recognizer.clone()` 取同一槽位；**锁只在单张推理期间持有**（不整批持有），两条路径互斥但可在照片之间交错；装配日志只在首次打印。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（photo-recognize 26→27）；`region_smoke` 重写为「冷/热两段」11 项全过——实测 **首次框选 3.07s（含模型装配）→ 第二次框选 1.87s（复用常驻），省 ~1.2s 装配**，槽位 None→Some 并保持，批量识别复用同一实例；`recognize_smoke` 5/5。**附带 A/B 结论（当日口径，后已推翻）**：给 `photo-recognize`/`ndarray` 加 debug `opt-level=3` 实测无收益（1.87s vs 1.82s），当时据此判断「瓶颈在 ONNX Runtime 的 C 库而非 Rust 侧」。该判断**是错的**——真正的热点是依赖 `matrixmultiply`（见上方 perf 记录），修掉后同一条热路径 1.87s → 286ms。A/B 本身没做错（photo-recognize 单独确实只值 12%），错在**没穷尽依赖**就下了结论。**代价**：模型常驻内存（org_det 40MB + BioCLIP int8 293MB + 名录 embedding 287MB，约 600MB+ 长期占用；此前识别完即释放）。
- **2026-09-22 feat(预览)：手动框选识别（漏检补充）——工具条「框选」toggle + 结果追加为主体**：解决「org_det 漏检的主体没法补」。引擎 `Recognizer::recognize_region`（跳过 YOLO 检测、直接对给定 bbox 裁剪分类）早已就绪，但预览**连画框都没有**（手册写的 Shift+拖拽从未实现，左键拖拽一直是平移）。① **交互**（`views/preview.rs`）：工具条加「框选」toggle（Lucide `scan` 图标，走完整图标集 `gpui_kit::assets::IconName`——`gpui_kit::component::IconName` 精简集里没有 Scan）；开启后左键拖拽画 warning 橙实框（叠加层实时更新），**松开即识别**；双击/滚轮缩放不受影响，非框选模式下拖拽仍是平移。② **坐标换算**（纯函数，可单测）：`model/preview_math.rs::region_bbox_from_drag`——视口坐标两点 → 归一化 0-1 bbox，越界夹紧、反向拖拽规范化、disp 非法返回 None；面积 < 0.04% 图面积视为误触不触发。③ **领域**：`Recognition::append_subject`——新主体 index = 现有最大 +1；**旧数据（subjects 空）先把顶层字段物化为「主主体」subject 0** 再追加（不覆盖旧结论）；状态重新聚合（任一有结论 → Confirmed）、`recognized_at` 刷新。④ **引擎桥**（`state/engine_ops.rs::start_region_recognition`）：后台线程装配 Recognizer + `recognize_region`（CPU 密集不占前台），前台合并（读 folder_db 现有记录 → `append_subject`）→ 落 folder_db → 回填内存摘要 → global_db 同步；框选无物种结论时不追加、仅状态栏提示；listener 内用 `defer_entity_action` 排到 effect 之后（同识别/扫描入口）。⑤ **action/状态**：`ToggleRegionSelect` action + `region_select`/`region_drag_start`/`region_bbox`/`region_recognizing` 四个字段；手册 §4.6 的 Shift+拖拽规格改成工具条 toggle、§13 的「框选识别只画框」缺口关闭。
  **验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（domain 31→34，新增 append_subject 三例；photo-ui 59→60，新增 region_bbox_from_drag）；新增无头冒烟 `region_smoke` 10 项（需 models/：扫描素材 / 框选模式 toggle 开关 / 自动识别基准 / 框选识别**追加**为主体 1→2 / `folder_db` 持久化主体数一致 / 全局索引落行 + 清临时行）全过（实测状态栏「框选识别：瓜笄霉（已作为新主体加入，共 2 个主体）」）；Xvfb 截图目检到工具条 scan 按钮（选中态灰底）与橙色框选叠加层。**遗留**：一次拖拽一次识别（连补多个主体需再拖）。~~识别器每次调用重新装配模型~~ 已于同日改为常驻缓存（见上一条）。
- **2026-09-22 feat(统计)：统计页数据源接线，global_db 写入方落地 + 多主体展开入库（ADR 0011 收尾）**：修掉「统计页（`T` 键）大概率是空的」这个已知缺口——`GlobalDb::replace_folder`/`upsert_rows` 此前全仓 0 调用。① **global_db 侧**（`crates/photo-engine/src/global_db.rs`）：`species_index` 表重建（派生索引，直接 DROP+CREATE 换主键最稳）——主键 `(folder, rel_path)` → `(folder, rel_path, subject_index)`，列 `bird_name` 随泛化更名 `species_name`；新增 `SpeciesRow::from_recognition(folder, rel, rec, date)`：每个「有物种结论」的主体一行（subject_index 展开），旧数据（subjects 空）以顶层 taxon 退化为单主体，无结论返回空 Vec；`replace_folder` 改多主体语义——本次扫到的照片以新主体集合为准（旧主体行清掉）、没扫到的（单层扫描子目录）磁盘存在才保留，幂等；`photos_of_species` 加 `DISTINCT rel_path`（同物种多主体照片列表不重复）。② **接线**（`crates/photo-ui/src/state/engine_ops.rs`）：`start_scan` 把 `state.global_db` clone 传进后台扫描 → 扫描完成后 `replace_folder` 全量替换当前文件夹识别行；`apply_recognition` 单张识别完成后 `upsert_rows`（date_taken 取 meta 的 EXIF 时间）；删除/移出后重扫自动清行。③ **UI**（`views/stats.rs`）：字段改名 `species_name`；副标题「已识别照片记录」→「已识别主体记录」、排行「{} 张」→「{} 条」（多主体展开后统计按主体记录计数）。④ **冒烟防污染**：`recognize_smoke` 退出前 `delete_folder_rows` 清掉临时目录的索引行（否则统计页会聚合冒烟数据）。**验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（engine 179→185，新增 from_recognition 展开/旧数据退化/未识别空/folder_db→global_db 集成链路/replace_folder 主体收敛/照片去重 6 用例）；无头冒烟 lease 15 / grid 4 / filter 8 / adjust 16 / recognize 5 全过，仓库 `data/global.db` 冒烟后无残留行。**遗留**：~~统计页右栏「选择左侧物种查看照片记录」是占位~~ 已补齐（见上一条）；EXIF 晚于扫描提取，首次扫描的 date_taken 多为 None（统计数据不展示日期，影响仅在排序/后续重扫）。
- **2026-09-22 feat(识别)：多主体识别，一张照片识别多个主体（ADR 0011）**：org_det 检测出的多个框不再只取一个，而是全部保留逐个分类。① **检测**（`detect.rs`）：`pick_best` → `pick_subjects`——去背景（近满幅框在有更小主体框时剔除）+ 按置信度降序贪心 + IoU ≥ 0.5 去重 + 上限 8 主体。② **分类**（`pipeline.rs`）：每主体各调一次 `Classifier::classify` 产出 `SubjectRecognition{index,bbox,taxon,class_index,confidence,candidates,failure}`；单个主体分类失败只让该主体 NeedsReview，不中断其他主体。③ **领域模型**：`Recognition` 新增 `subjects: Vec<SubjectRecognition>`，**顶层字段恒 = 主主体（subjects[0]）**，兼容既有展示/筛选/持久化；`CaptureMeta` 新增 `subjects: Vec<SubjectSummary>`。④ **持久化**：`recognition` 表链末尾加 `subjects TEXT` JSON 列（**不改主键**——改 `(rel_path, subject_index)` 会波及全部读写/同步/迁移且不兼容旧数据，顶层去规范化 + JSON 列方案单主体零改动、旧行读回空 Vec 由 UI 退化为单主体）。⑤ **UI**：网格 >1 主体 cell 右下角「×N」徽标；信息栏主主体在标题行、下方列「另有 N 个主体」；物种筛选改「任一主体命中即保留」。⑥ 照片状态聚合：任一主体有结论 → Confirmed；全部失败 → NeedsReview；无框 → Unrecognized。**验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（domain 31 / config 18 / engine 179+1 / recognize 26+1 / photo-ui 59，新增多主体 roundtrip/聚合/筛选/serde 用例）；真实照片 `P1046603.jpg` → 2 框 2 主体（长耳鸮 71.0%/72.5%）、`P1024672.jpg` → 2 主体，单主体照片结果不变。**遗留**：`global_db` 跨文件夹索引无写入方，多主体入库未接线（届时 `species_index` 需按主体展开）；多主体标注/拒识阈值未做。
- **2026-09-22 refactor(识别)：接入 org_det 通用检测，删除鸟眼锐度与修正对话框（ADR 0010）**：识别管线收尾成「通用物种」。① **检测器换成 org_det**（Ultralytics YOLOE-26s-seg，开放词表 19 个生物粗词）：`detect.rs` 重写为解码 `[1,300,38]` 输出（实测布局 `[x1,y1,x2,y2, conf, cls, 32×掩码系数]`，640 空间像素、图内已 NMS、空槽位全 0）；候选取最高分但**近满幅背景框（树冠/天空）让位于更小主体框**；`detect.onnx`（单类鸟）退役删除。实测 A/B：鸟照 6/7 框位与旧检测器重合、1 张漏检退整图（BioCLIP 仍给正确种）；**花卉照旧检测器 0 框、org_det 给 flower 0.78 → 端到端识别出紫薇**。② **鸟眼锐度整链删除**：`eye.rs`/`sharpness.rs`/`Recognizer::eye_session`/`quality.rs`（无调用方死代码）删除；`SortBy::EyeSharpness` 与排序下拉「锐度」档删除（旧配置值回退文件名）；连拍选优 `best_frame` 回到「文件尺寸→路径」；信息栏/统计页/设置页去掉锐度展示与条目；`folder_db`/`global_db` 末尾追加 `DROP COLUMN eye_sharpness/eye_bbox` 迁移收敛 schema。③ **人工修正物种整链删除**：`correct_dialog.rs`（本就无打开入口）、`ActiveDialog::Correct`、`engine_ops::apply_species_correction`、`folder_db.update_recognition_species`、`global_db` 的 `correction_log`/`log_correction`/`correction_stats`/`frequent_species`、recognize 的 `CatalogEntry`/`all_species`/`search_catalog`/`get_species_by_id` 全删（名录只留 BioCLIP 主路径 `resolve_latin`）。④ **资产瘦身**：`data/bird_catalog.db` 重建为 `animal_info(id, latin_name, cn_name)` 三列（56,542 行不变，11.5MB→3.9MB）；`models/{bird_model,eye,detect}.onnx`（共 64MB）与 `data/global.db`（派生索引）删除；全部备份在 /tmp/pt-asset-backup/。**验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（domain 29 / config 18 / engine 177+1 / recognize 23+1 / photo-ui 57）；端到端三张真实照片（鸟/花/漏检鸟）全部 Confirmed 且物种正确；缺 org_det.onnx 报可读 ModelLoad。**代价**：org_det 对个别鸟照检出置信低于旧专用检测器（漏检时丢主体定位）；连拍选优失去锐度判据；植物/真菌预测无法人工纠正（修正功能删除）。
- **2026-09-20 refactor(识别)：移除 BirdModel 后端，识别器收敛为 BioCLIP 单一后端（ADR 0009）**：按「不需要鸟类识别、全部改成 BioCLIP、要一个通用识别模型」的要求，把 `RecognitionBackend { BioClip, BirdModel }` 两档位与设置页切换开关整体删掉。① **photo-config**：删 `RecognitionBackend` 枚举与 `AppConfig.recognition_backend`（旧 `config.toml` 里的 `recognitionBackend` 键被 serde 静默忽略，无需迁移）。② **photo-recognize**：`Recognizer::new(models_dir, catalog_db)` 去掉 `backend` 参数、固定装配 BioCLIP；删 `BirdModelClassifier`（224 ImageNet 预处理 + softmax Top-5 + `sp_cls_map` 映射）与整个 `classify.rs`；`catalog.rs` 删 `resolve_class` / `resolve_top_candidates` / `query_animal` / `ClassificationOutput`（`sp_cls_map` 再无消费方），补 `resolve_latin` 单测（BioCLIP 主路径：命中 / 全物种下查不到=None 不是错 / 无中文名照样命中）；`Classifier` trait 与 `Classified` 保留，管线仍不关心后端实现。crate 文档「鸟类识别」改为「物种识别」。③ **photo-ui**：设置页删「识别器后端」分段开关，「Bird Model 分类网络」换成「物种分类网络 BioCLIP 2」+「离线物种标签包 data/taxon/」，`engine_ops` 去掉后端取值与状态栏文案分支。④ **清理**：`photo-recognize` 不再依赖 `photo-config`；示例 `recognize_file` 去掉第 4 个参数，`debug_eye`/`calibrate_eye`/`recognize_region` 改新签名。⑤ **顺带修正**：设置页两处写死的「YOLOv8」文案改成实测的 **YOLO26s**（解析 `models/detect.onnx` 元数据：`Ultralytics YOLO26s`、`task=detect`、`names={0:'bird'}`、`end2end=True`、输出 `[1,300,6]`）。**验证**：`cargo check --workspace --all-targets` 0 warning；`cargo test` 全绿（domain 30 / config 18 / photo-recognize 36+1 ignore / photo-ui 59；engine 190+1 未受影响；recognize 侧净减 11 个 bird_model 专属单测：classify.rs 6 + catalog 4 + 冗余真机冒烟 1）。**未做**：`models/bird_model.onnx`（26MB）文件仍在磁盘上未删，只是不再被引用、可不再打包；`org_det.onnx` 通用检测器仍未接线；修正/检索对话框仍只搜鸟纲（`gang_cn = '鸟纲'`），植物/真菌预测无法人工纠正。
- **2026-09-19 feat(识别)：接入 BioCLIP 2 全物种后端 + 识别器可切换（ADR 0008）**：识别子系统从「鸟类闭环」泛化成「物种」，并把 BioCLIP 2 接成可切换的后端。① **领域模型**：`BirdMatch → TaxonMatch`（`taxon_id: Option<i64>` + `cn_name`/`latin_name`/`cn_level`/`ranks` + `display_name()`）、`BirdCandidate → TaxonCandidate`、`Recognition.bird → .taxon`、`CaptureMeta.bird_* → taxon_*`、`FilterCriteria.bird_names → taxon_names`；`Confirmed` 语义改为「模型给出了物种结论」，不再要求名录命中。② **后端可切换**（`photo-config::RecognitionBackend`，默认 `BioClip`）：`photo-recognize` 新增 `classifier.rs`（`Classifier` trait + `Classified` + `BirdModelClassifier`）与 `bioclip.rs`（int8 图像塔 → 与 `data/taxon/` 的文本 embedding 做 sgemm 余弦检索 → 标签即学名 → 种属科中文名三级回落 → `resolve_latin` 补 `taxon_id`）；检测无框时 BioCLIP **退回整图识别**（花卉/昆虫/真菌这类单主体照片走这条路，`whole_image_on_no_detection`）。`Recognizer::new` 变成三参数（models_dir / catalog_db / backend），BioCLIP 资产固定在名录库同级 `data/taxon/`。③ **持久化**：`recognition` 表新增 `latin_name`/`cn_level` 两列（migration 链末尾 `ALTER TABLE`；BioCLIP 大多数预测 `taxon_id=NULL`，不存学名重载后就只剩空名）。④ **资产随包**：`models/bioclip2_model_int8.onnx`（307MB）+ `data/taxon/`（中国名录子集包 93,452 类 / 287MB，工具在 `bioclip_demo/data/build_taxon_pack.py`，GBIF 抽样验证 `verify_china_pack.py`）；许可：BioCLIP 2 权重 MIT、TreeOfLife-200M CC0-1.0。⑤ **UI**：设置页「推理模型与资产状态」加「识别器后端」分段开关（`save_config` 落盘），`engine_ops` 在后台线程前取出后端值；展示统一走 `taxon.display_name()`（没有中文名时显示学名）。**实测**：`三宝鸟.png` → BioCLIP `Eurystomus orientalis` 74.8%（bird_model 同题 93.5%，但候选全是「未映射」，暴露 1385/10573 的映射缺口）；梅花两张 → `Prunus mume`（一张走检测假框、一张走整图回退）；`cargo test` 全绿（domain 30 / config 18 / engine 190+1 / recognize 45+2 / photo-ui 59）；`recognize_smoke` 5/5（BioCLIP 后端下进度与取消正常）。**未做**（见 `docs/open-questions.md` 与 ADR 0008 的「实施状态」）：`backend`/`asset_version` 落库、`ranks` 持久化、通用检测器接线（实测花朵会被单类鸟检测器给假框）、多主体、拒识阈值、世界包、批量并发。
- **2026-09-19 fix(photo-ui)：文件名只显示主名、缺扩展名（用户报「显示全部的文件名称」）**：`photo-domain` 里早就有 `CaptureMeta::display_name()`（base_name + 主路径的真实扩展名，注释还专门写了「别用 primary_format 拼后缀，否则 .jpg 会显示成 .jpeg」），但全仓**没有任何 UI 用它**——网格 cell 与右栏 Hero 都直接显示 `base_name`（file_stem），于是 `P1082920.RW2` 只显示成 `P1082920`。改法：两处都改用 `display_name()`；网格信息条里文件名占满剩余宽度（`flex_1().min_w(px(0.))`，文件大小 `flex_shrink_0`），列窄时仍会截断，所以给**整个 cell** 挂 tooltip 显示完整文件名（挂在 cell 上而不是名字元素上：cell 本来就有 `on_mouse_down`，不额外加子 hitbox，避免影响点选）。验证：Xvfb 截图确认网格显示 `gs_01.jpg`/`gs_02.jpg`、右栏 Hero 显示 `gs_00.jpg`；用 XTest 真注入鼠标实测——悬停 cell 弹出 `gs_04.jpg` tooltip 气泡；点击 cell 图片区后选中态从 gs_00 移到 gs_04（信息条底色 `F0F7FF` ⇄ `FFFFFF` 互换），证明 tooltip 没破坏点击选片。`cargo test -p photo-ui --lib` 55 passed、`grid_scroll_smoke` / `filter_bar_smoke` / `lease_smoke` / `adjust_smoke` 全过。
- **2026-09-19 fix(photo-ui)：切到 5 列时整行溢出、最后一列被右栏裁掉（用户报「切换到5张的时候宽度不对」）**：根因是 cell 上写死的 `min_w(px(160.))`——它是弹性项的最小宽度，可用空间不够时**不再收缩**，于是「列数 × 160 + 间距」直接超过列表视口，而 `uniform_list` 横向不滚动，多出来的部分只能被裁掉：窗口 1100、左右侧栏展开时列表视口 584，5 列每列只有 110 可用 → 行宽 832 > 584 → 第 5 列（4 列时是第 4 列）被裁。改法：① cell 改 `min_w(px(0.))`，让它随可用宽度继续收缩（行宽恒等于视口宽，不再溢出）；② 缩略图边长改按**列表自己的视口宽度**（`grid_scroll.viewport_bounds()`，与滚动条同源）算，而不是外层容器实测宽——两者在布局边界情况下会不一致，用容器算会让图片高度和 cell 宽度对不上；`thumb_edge_for` 也去掉了 160 下限（否则图片会比 cell 宽）。验证：`[diag]` 打印确认 窗口 1100/5 列 → 容器 600、列表视口 584（3、5 列一致），窗口 1400 → 容器 900、视口 884；Xvfb 截图确认 5 列在 584 视口里每格 110px 正方形、五列完整可见无裁切；`grid_scroll_smoke`（3/5 列、两种窗口）、`lease_smoke`、`adjust_smoke`、`filter_bar_smoke`、`cargo test -p photo-ui --lib` 全过。**注**：用户截图里那组几何（由图片高 243 反推容器 1263 > 窗口 1168）在本地各种窗口尺寸下都复现不出来，怀疑那张图是裁剪/缩放过的；如果实际窗口里 5 列仍被裁，需要按 `[diag]` 行提供窗口宽与侧栏状态再查。
- **2026-09-19 feat(photo-ui)：筛选栏的排序方式与列数改成下拉**：用户指着筛选栏右侧的「文件名 ↑ 5 列」说「这两个改成下拉」。原来这两个是**点击循环**按钮（排序在 7 档枚举里循环、列数 2→5 循环），想跳到某一档得连点好几次，还看不到全部选项——而手册 §9.4 本来就写的是「`排序` 下拉…→ `每行图片数 2–5` 下拉」，代码是偏离了规格。改法：改用 gpui-component 的 `Select`（与设置页字体选择器同一套）——`model/sort.rs` 抽出 `SORT_OPTIONS` / `GRID_COL_OPTIONS` 选项表与 `sort_by_value`↔`sort_by_from_value`、`grid_columns_from_value`（非法值回退、列数钳制 2–5，+4 单测）；`AppState` 持有 `sort_select`/`grid_cols_select` 两个 `SelectState`（`ChoiceSelectState` 类型别名，原 `FontOption` 泛化成通用的 `ChoiceOption`）并在 `AppState::build` 里建（需要 Window）+ 订阅 `SelectEvent::Confirm`；排序走新入口 `set_sort_by`（重算管线）、列数走 `set_grid_columns`（钳制 + 写回配置 + `save_config`）；设置页改列数时调 `sync_grid_cols_select` 保持下拉选中项一致。升降序仍保留为独立图标按钮。验证：`cargo test -p photo-ui --lib` 55 passed（新增 4 个选项表/映射用例）；新增无头冒烟 `filter_bar_smoke` 8 项全过（含 emit 真实 `SelectEvent::Confirm` 改状态、设置页改列数后下拉同步）；Xvfb 截图确认折叠态渲染为「文件名 ▾ / ↑ / 4 列 ▾」。
- **2026-09-19 fix(photo-ui)：收起侧栏后网格缩略图被裁成扁横条（用户报「左右侧栏隐藏的时候图片很不好看」）**：现象是收起左右停靠区后 cell 变宽，照片被 `ObjectFit::Cover` 裁成 1.9:1 的横条。根因：图片区高度写死 `h(px(170.))`，宽度却是 `flex_1` 跟着容器走——侧栏一收 cell 从 ~176px 涨到 323px，宽高比从 1.04:1（接近手册要求的正方）变成 1.88:1。改法：把「固定高度」换成「按容器实测宽度算出的正方边长」——网格根节点 `on_prepaint` 把容器宽回填 `AppState.grid_viewport_size`（沿用 preview 视图的实测手法，首帧用「窗口 − 活动栏 − 停靠区」估算），边长 =（列表视口宽 − 列间距）/ 列数，再当确定像素高度喂给 `uniform_list`。踩到两个坑：① 直接上 `aspect_square`/`aspect_ratio` 会坏——`uniform_list` 按 item 的 **MinContent 高度**探测行高，宽度→高度联动时探测结果不对，首行图片被压扁、后续行互相叠；② 固定高度的图片区/信息区必须 `flex_shrink_0`，否则会被 flex 压缩，行高同样被探小。验证：Xvfb 截图（`grid_scroll_smoke` 新增 `PHOTO_SMOKE_HIDE_PANELS=1` 复现「收起左右侧栏」场景）量得 cell 宽 323px、图片区高 322px（正方），行距均匀、信息区完整；`grid_scroll_smoke` 4 项、`lease_smoke`、`adjust_smoke`、`cargo test -p photo-ui --lib` 全过。
- **2026-09-19 chore(photo-ui)：删掉顶栏那个标错名的「连拍」tab**：用户问「连拍 tab 是干啥的」——查清它是 GPUI 重写时的错标：pill id 是 `pill-view-slideshow`、派发 `Slideshow`、进 `ViewMode::Slideshow`，渲的是 `render_slideshow`（全屏单图 + 3s 自动播放），手册 §3.3/§5.6 与设置页快捷键都叫它「幻灯片」。按用户「删除」的要求移除该 pill（顶栏现在是 `网格 / 单张 / 统计`，正合手册 §9.1 的规格）。**幻灯片视图本身与 `S` 键保留**（入口变成只走键位），要整体删除该视图另说。验证：`cargo check -p photo-ui --examples` 无 warning；`grid_scroll_smoke` 通过；Xvfb 截图确认顶栏只剩三个 tab。
- **2026-09-19 chore(photo-ui)：按用户要求整体删除「对比」功能**：用户报「把对比删除」。删掉的是整套 CompareView 而不只是入口：`views/compare.rs` / `model/compare.rs` / `examples/compare_smoke.rs` 三个文件，`Compare` 与 `ToggleCompareAxis` 两个 action，`C` / `L` 两个键位（键位表 48 → 46），顶栏「对比」pill，`ViewMode::Compare` 变体与 `view_before_compare` / `compare_indices` / `compare_focused_slot` / `compare_axis` / `compare_images` / `compare_requested` 六个状态字段，`engine_ops::load_compare_master`，以及设置页的「连拍对比模式」快捷键条目、`model/tests.rs` 末尾 4 个对比用例与手册 §3.3 / §4.6 / §5.3 / §5.4 / §5.6 / §10.2 / §13 的对比规格。`mark_indices` 与 `Esc` 优先级链相应简化（对比分支删除后重新编号）。注意：删除前 `views/compare.rs` 有未提交改动、`model/compare.rs` 与 `compare_smoke.rs` 还是未跟踪文件，已按要求先备份到仓库外 `/tmp/pt-compare-backup/`（含 `views_compare.patch`）。验证：`cargo check -p photo-ui --examples` 无 warning、全仓再无 `ViewMode::Compare`/`compare_*` 残留标识符；`cargo test -p photo-ui --lib` 51 passed（原 54 减去 3 个对比用例）；`lease_smoke` / `adjust_smoke` / `grid_scroll_smoke` 全过。
- **2026-09-19 fix(photo-ui)：网格视图没有滚动条（用户报「网格视图，没有滚动条」）**：现象是网格能滚（滚轮生效）但右缘什么都不显示，长目录里完全不知道自己在第几屏。根因是 **GPUI 的溢出滚动容器只负责滚、不负责画**：`uniform_list` 自己只设 `overflow.y = Scroll`，滚动条是独立组件；`render_photo_grid` 既没 `track_scroll` 绑句柄也没渲染 `Scrollbar`，而 `theme/mod.rs` 里 `scrollbar_thumb` 那套令牌早就定义好了、只是没人消费。改法：`AppState` 新增 `grid_scroll: UniformListScrollHandle`（跨帧持有——滚动位置与滚动条同源），网格每帧 `uniform_list(...).track_scroll(&state.grid_scroll)` 并把 `Scrollbar::vertical(&state.grid_scroll)` 叠在 `relative()` 包装层的列表视口上（thumb 的 offset/长度由同一句柄推导，颜色与圆角走 gpui-component 主题投影）。验证：新增无头冒烟 `grid_scroll_smoke` 4 项（自建 48 张 JPEG：句柄拿到真实视口 595px / 内容 3952px 高于视口 / 写句柄偏移跨帧保留 -200px）；Xvfb 截图目检到右缘 8px 圆角 thumb（限高 82px 的有界灰条），改偏移后 thumb 的 y 从 186 移到 195；`cargo test -p photo-ui --lib` 54 passed，`lease_smoke` / `compare_smoke` / `adjust_smoke` 全过。已知同类遗留：统计页鸟种榜与导入弹窗内容用的是裸 `overflow_y_scroll()`（同样没有滚动条），胶片条按手册 §9.6 要自绘横向滚动条也还没做。
- **2026-09-19 fix(photo-ui)：调整面板整个是占位（用户报「调整面板没用」）**：现象是右栏「调整」tab 只有三根静态灰条——拖不动、没有数值、改不了图。根因是 GPUI 重写时只搬了骨架：`render_adjustments_tab` 的形参写成 `_state / _meta`（故意不用），全仓既没有调整参数状态，也没有 folder_db 读写与预览重算；engine 侧 `adjustments::apply_tone8/16`、`folder_db.adjustments`、ADR 0007 早就绪，只是没人调用。本次把 ADR 0007 的 v1（除导出）接回 GPUI：① 纯逻辑 `model/adjust.rs`（曝光 0.05 量化 / 对比度饱和度取整、chip 文案、相对路径键、`AdjustField`，10 单测）；② `ImageManager::render_adjusted_master` 取 2560 母版像素（内存缓存最近 2 张，拖动只重算色调 + 重编码，不重复解码原图）→ `apply_tone8` → JPEG，跑后台 executor、主线程零像素工作，中性参数短路回未调整母版；③ `AppState` 状态机——`ensure_adjustments_loaded`（面板与预览两个渲染入口都调用，幂等）切图先 flush 旧图、350ms 去抖写 `folder_db.adjustments`、`adjust_render_seq` 只认最新一帧、`Drop` 与换目录前强制 flush（换目录必须先 flush，否则相对路径会算到新目录）；④ 面板换成三条 gpui-component `Slider`（懒创建 `SliderState` + Change 事件订阅）+ 数值 chip + 单项重置 + 「全部重置」+「已调整」徽标。顺带堵两个竞态：未调整母版加载晚于调整预览完成时不覆盖它；有调整时 1:1 不切原图（原文件没有烘焙参数，否则调整效果静默消失）。已知遗留：有调整时 1:1 是放大母版（偏软）；RAW 调整走的是 8-bit 2560 母版（ADR 0007 设想的 half_size + 16-bit 母版未做，大范围拉曝光仍会条带）；全尺寸重算与「调整 tab 导出」未接线（导出弹窗本身也还是占位）。验证：`cargo test -p photo-ui --lib` 54 passed；新增无头冒烟 `adjust_smoke` 16 项（自建 JPEG：装载参数 → 滑杆事件量化 0.37→0.35 → +1 EV 后预览亮度 149.0→202.9 → 350ms 落库 → 原文件字节不变 → 重置回原图并复位）。
- **2026-09-19 fix(photo-ui)：X11 下「复制图片到剪贴板」其实什么都没复制**：给冒烟钉住 X11 后端之后 `clipboard_smoke` 立刻红了——`写剪贴板成功` 但读回为空。根因是 `write_image_to_system_clipboard` 每次都 `arboard::Clipboard::new()`、设完图片函数返回即 drop：**X11 的剪贴板内容由进程持有**（应答 X 请求时才提供数据），drop 就等于放弃选择所有权，于是复制静默失效。Wayland 的 data-control 由合成器接管，所以之前在桌面会话里用着是好的。改法：`engine_ops` 加 `static CLIPBOARD_OWNER: OnceLock<Mutex<Option<arboard::Clipboard>>>`，实例复用到进程退出（与多数 X11 应用一致）。验证：`clipboard_smoke` 在 Xvfb/X11 下 `CLIPBOARD_E2E_OK 64x48`。
- **2026-09-19 fix(冒烟)：无头冒烟在 Wayland 会话下没走 Xvfb，渲染驱动的检查会撒谎**：查「全部识别没有进度」时发现 `compare_smoke` 的「对比窗格加载的是 2560 母版」开始稳定失败（`requested = []`、`images = []`）——加 `eprintln` 确认 `render_compare_view` **一次都没被调用**。根因不在业务代码：GPUI 的 `platform::guess_compositor()` 只看环境变量，`WAYLAND_DISPLAY` 非空就选 Wayland，而 `xvfb-run` 只提供 X 显示——于是冒烟窗口落到用户真实桌面，帧由真实合成器决定（遮挡/最小化时不产帧），渲染驱动的行为（对比母版、预览母版）就随环境时好时坏：同一份代码 00:23/00:37（Wayland 合成器恰好产帧）13/13，01:00 起稳定 12/13；`env -u WAYLAND_DISPLAY` 跑立刻 13/13 且 `[cmp-render]` 打印 8 次。改法：新增 `photo_ui::app::prepare_headless_smoke()`（把 `WAYLAND_DISPLAY` 置空 → GPUI 判空即未设置 → 走 X11），5 个 GPUI 冒烟在 `application()` 前调用，`PHOTO_SMOKE_ALLOW_WAYLAND=1` 可跳过。顺带把 `compare_smoke` 的失败信息改成打印 `(thumb_len, master_len)` / requested / images，下次一眼能看出是没加载还是没渲染。验证：`lease_smoke` 15/15、`clipboard_smoke`、`compare_smoke` 13/13、`recognize_smoke` 5/5 全部在文档里的原命令（带 `WAYLAND_DISPLAY`）下通过。
- **2026-09-19 fix(photo-ui)：批量识别占住前台执行器 → 状态栏没有进度**：现象「点了全部识别看不出在跑」。根因是 `start_recognition` 的 `cx.spawn` 循环里**没有任何 `.await`**，而循环体是同步 ONNX 推理（每张几百 ms）：`recognize_done/recognize_current` 每张都在更新也 `cx.notify()` 了，但 GPUI 前台执行器（渲染 + 事件循环）整批被占住，帧根本没机会画——进度直到全部结束才闪一下，「取消识别」按钮同样点不动。改法：与缩略图后台管线同构——`Recognizer::new` + 逐张 `recognize` 移进 `background_executor().spawn`，结果经 `std::sync::mpsc` 回传；前台每 250ms `try_recv` 一批，**在前台**落 `items` 与 `folder_db`（SQLite 连接不跨线程）、推进 `recognize_done`、`cx.notify()`；后台跑完或被取消都补一个 `Finished` 哨兵，前台据此收尾（取消时状态栏文案区分「识别已取消：完成 n/m」）。状态栏识别分支补 4px 进度条与文件名截断。验证：新增无头冒烟 `recognize_smoke` 5 项——识别途中能观察到 `0 < done < total`（旧实现下必挂）/ 跑完 `done == total` 且每张都有识别状态 / 置取消标志后 5s 内停下。已知遗留：~~`recognitionThreadCount` 配置项仍未接线~~ 已于 2026-09-22 **删除**（实测并发无收益，见顶部配置记录）。
- **2026-09-19 fix(config)：配置目录终于认 `XDG_CONFIG_HOME`（顺带修 `lease_smoke` 假失败）**：`determine_config_path()` 原先硬编码 `~/.config/pt`，而所有无头冒烟的跑法都写着 `XDG_CONFIG_HOME=/tmp/... 隔离配置，不碰真实配置`——**那句注释是假的**，每次冒烟都在读写用户真实配置（我验证时也触发过它重写 `~/.config/pt/config.toml`）。后果之一就是 `lease_smoke` 的「左停靠区宽度来自配置」检查硬编码期望 `200`，而真实配置里 `leftPanelWidth = 324`（拖宽回写的）→ 稳定 14 过 1 挂；用 `HOME=/tmp/pt-fake-home` 跑则 15 过，证明与业务无关。改法：新增 `config_dir()`，优先级 `PHOTO_CONFIG_DIR`（值即目录）→ `XDG_CONFIG_HOME/pt` → `~/.config/pt`（Windows 保持 `%USERPROFILE%\.config\pt`，刻意不用 `dirs::config_dir()` 的 `%APPDATA%`），解析逻辑抽成纯函数 `config_dir_from()` 并覆盖 5 条分支单测；`lease_smoke` 的期望值改成直接读配置文件（`clamp(200,480)`），不再硬编码。验证：`cargo test -p photo-config` 18 passed；`lease_smoke` 真实配置 15 过、`XDG_CONFIG_HOME` 隔离跑 15 过且真实配置 mtime 不变。
- **2026-09-18 feat(photo-ui)：顶栏加「全部识别」按钮**：批量识别的入口此前只有键位（`B` 所选 / `Ctrl+B` 目录全部未识别 / `Ctrl+Shift+B` 强制重跑），鼠标用户看不见。顶栏右侧（扫描进度与刷新之间）加一个 secondary 实心按钮，直接 `dispatch_action(RecognizeAllUnrecognized)`——与 `Ctrl+B` 同一条动作路径，不复制识别逻辑。口径就是 `recognition_status == None` 的照片，label 直接带剩余张数（`全部识别 3`）；识别中显示「识别中…」禁用，没有未识别照片显示「全部已识别」禁用，无照片显示「全部识别」禁用。**gpui 的 disabled 会屏蔽 hover，禁用态没有 tooltip**，所以状态必须写进 label 本身。验证：`cargo test -p photo-ui` 44 passed；Xvfb 截图核对两种状态（「全部识别 3」实心可点 / 「全部已识别」灰掉）。
- **2026-09-18 fix(photo-ui)：对比入口静默失败（用户报「对比没用」）**（**该功能已于 2026-09-19 按用户要求整体删除，见顶部记录；本条仅作历史**）：现象是点顶栏「对比」/ 按 `C` 之后什么都没发生，用户根本不知道要 Ctrl 多选 2 张。根因不在对比视图本身——`app.rs` 的 Compare 监听器只在凑够 2 张时才切视图，凑不够时仅写一条 4 秒状态栏消息，而状态栏右侧被后台「缩略图 x/y」进度占着优先级（`status_bar.rs` 优先级 3 > 4），消息根本露不出来。改法：**凑不够 2 张也进对比视图**，中间显示引导卡片（现状说明 + 三条编号步骤 + 「返回网格去多选」按钮），状态栏消息保留。顺带修同一监听器里的下标错位：`burst_groups` 的键是「显示序位置」而旧代码拿 items 下标去查、又把查出来的位置当 items 下标渲染，只要排序变化或筛选收窄，连拍组对比就画**别的照片**；换算收进 `model/compare.rs::resolve_compare_indices` 并补 3 个单测。对比窗格同时接上 §7 的母版图源（原来用 440 网格缩略图，窗格一大就糊，母版未就绪先用缩略图占位、同尺寸排布无跳变）并改成两列（3–4 张走 2×2）。另加**对比方向切换**：顶栏「方向」分段控件或 `L` 键在「左右」/「上下」间切——左右先摊行、上下先摊列，2 张时即 1×2 / 2×1（横幅选上下、竖幅选左右最省空白），3–4 张两种方向都是 2×2 只是摊开顺序不同；`h_flex` 默认 `items_center`，跨轴显式 `items_stretch` 否则窗格会缩成内容高度；顶栏加 `flex_wrap`，中央区窄时「方向 + 退出」折到第二行（此前退出按钮直接被裁掉）。Xvfb 下截图逐帧核对过两种方向的窗格几何与顶栏。验证：`cargo test -p photo-ui` 44 passed；新增无头冒烟 `compare_smoke` 13 项全过。已知遗留：§4.6 的同步缩放/平移仍未接线（见手册 §13）
- **2026-09-18 chore(photo-ui)：单图预览图标换成 🖼（Lucide `image`）**：左活动栏「单图预览 (G)」与顶栏「单张」原来都用 `Frame`，渲染出来是个 `#`，跟旁边的「网格」图标分不清；改用语义直白的图片图标。顺带把这两个文件的 `IconName` 从 gpui-component 的精简集（~100 个）换成完整 Lucide 目录 `gpui_kit::assets::IconName`（photo-ui 已 `with_assets(AllAssets)`，1830 个图标全可用），不再受精简集限制
- **2026-09-18 chore(photo-ui)：删除左活动栏的「智能识别」图标**：没选中照片时它是 disabled（gpui 禁用态不显示 tooltip），图标语义也不直观——认知成本大于收益，直接删掉。识别入口保留 `B` 键与右栏「重新识别」。左栏现为：左栏显隐 / 打开照片目录 / 进入预览，底部主题切换；`docs/gui-design-manual.md` §9.2 同步
- **2026-09-18 fix(photo-ui)：所有图标按钮悬停没有 tooltip（侧边栏尤其明显）**：根因不在按钮本身——窗口根视图直接是 `AppState`，而 gpui-component 的 tooltip 挂在 `Root` 的 overlay 上（`Root::tooltip_overlay` 用 `window.root::<Root>()` 查找，查不到就静默 return），于是**全 app 的 `Button::tooltip` 从来没渲染过**。修法：`main.rs` 用 `Root::new(app_state, window, cx).bordered(false)` 包根视图。顺带补齐 14 个「只有图标、没有提示」的按钮：预览缩放 −/＋、幻灯片上一张/播放暂停/下一张、状态栏「取消识别」、筛选栏 5 个清除按钮、3 个弹窗关闭按钮。验证：Xvfb 下用 XTest 注入鼠标移动悬停左栏图标，截图出现「打开照片目录 (Ctrl+O)」；`clipboard_smoke` 断言 `window.root::<Root>()` 存在（tooltip 前提）且剪贴板通路仍通；`cargo check -p photo-ui --examples` 通过。已知遗留：disabled 按钮不显示 tooltip（gpui 的 `InteractiveElement::disabled` 屏蔽 hover）
- **2026-09-18 feat(photo-ui)：复制图片到系统剪贴板（Ctrl+C / 预览「复制」）**：补齐删除 Tauri 版后缺的 `copy_image_to_clipboard`。解码口径与原版一致——常规格式读原文件全尺寸解码，RAW 走 `ThumbnailCache::get_or_generate_full`（AHD 全尺寸 JPEG），原文件解不开（DNG/TIFF/HEIF）回退 full 母版——再转 RGBA8 交给 `arboard::set_image`。没用 GPUI 自带剪贴板：gpui-pre 的 X11/Wayland 后端只写文本，图片项会被静默丢弃（Windows/macOS 才认）。新增依赖 `arboard`（features `wayland-data-control`，Wayland 下走 wl-clipboard-rs）。解码放后台 executor（39MP RGBA ≈157MB，不冻 UI），写剪贴板回主线程，结果落状态栏。验证：`cargo test -p photo-ui` 41 passed（新增 2 个解码用例：常规格式走原文件路径、全失败时正确报错）；Xvfb 下 arboard 图片写→读回环 4×3 字节一致
- **2026-09-18 chore：删除 Tauri v2 版前端（crates/photo-tauri）**：GPUI 版（crates/photo-ui）已是唯一前端，删除 Tauri v2 + Vue 3 的前后端目录（167 个跟踪文件，含 node_modules 共 171MB）——根 `Cargo.toml` 移除只被它使用的 workspace 依赖（tauri / tauri-build / tauri-plugin-dialog·opener·clipboard-manager·single-instance / tauri-specta / specta-typescript / embed-resource / font-kit / rust-embed），domain/config/recognize 上可选的 `specta` feature 保留（默认不启用、无消费方）；`.gitignore` 去掉 tauri target 项；README / AGENTS / CONTEXT 改为描述 GPUI 版。photo-tauri 此前已不在 workspace members 里，删除不影响 `cargo build`。验证：`cargo metadata` 成员 6 个、`cargo check -p photo-ui` 通过、`Cargo.lock` 无变化
- **2026-09-18 feat(photo-ui 预览)：1:1 接上全分辨率图源（修「预览糊」）**：现象「单张预览发糊」经实测定位为**图源选择**而非解码质量——统一缩到 812px 显示尺寸下，派生 2560 母版 lapVar 165.6 与 AHD 全尺寸 171.3 基本无差（fit 视图不糊），但 1:1 时 `one_to_one = zoom==0 && !is_raw` 对 RAW 恒 false，显示框按 EXIF 自然尺寸（8152×5432）排布、画的却是 2560 母版 → **放大 3.18 倍**，lapVar 4.3 vs 真 1:1 的 48.7（糊 11 倍）；母版未就绪时显示的 440px 网格缩略图占位 lapVar 35.0 是另一个糊源。photo-tauri 的 `ptimg://full` 早有全分辨率路径（`ThumbnailCache::get_or_generate_full`：AHD 全尺寸 + `full` 变体落盘缓存），photo-ui 未接线。本次补上：`ImageManager::load_full_image`（内存只留最后一张，44MP 全尺寸 RGBA ≈177MB）+ `engine_ops::load_preview_full` + AppState `preview_full/preview_full_request`；判据抽成纯函数 `preview_math::exceeds_master_res`（显示长边 > 母版 2560 → 换真原图，1:1 与高倍放大同一条路）。实测 P1082800.RW2：全尺寸冷启 1.97s / 内存命中 9µs（8152×5432）。验证：`cargo test -p photo-ui`（38，含边界用例）、`lease_smoke` 15 项、新增无头冒烟 `preview_full_smoke` 5 项（fit 不加载 / 1:1 加载 / 路径不串 / 字节量级）、`master_bench` 增加 1:1 档计时
- **2026-09-18 fix(RAW 预览偏暗)：显示母版重新开启自动亮度 + 内嵌快路径修复**：事故现象「RAW 预览比机内 JPEG 明显偏暗」根因不在白平衡——`rawlib::DecodeOptions::preview()` 为省一趟直方图扫描把 `no_auto_bright` 置 true，而 `full()`/`preview16()` 均为 false，导致 fit 母版与 1:1/调整页曝光不一致。实测 P1082800.RW2（Lumix 47MP RW2）：机内 JPG luma 76.6 / 内嵌 JPEG 75.9 / 应用母版 **48.1** / full() 93.9；白平衡 R/G=1.17 B/G=0.966 与内嵌 JPEG 1.21/0.969 基本一致（关相机 WB 则 B/G=0.65 明显偏黄），故只改曝光口径：新增 `display_preview_options()`（half_size+bilinear+sRGB+相机 WB+**自动亮度**），`decode_raw_impl` 改用它 → 母版 luma 93.8≈full() 93.9。另修死代码快路径：LibRaw 的 `libraw_processed_image_t` 对 JPEG 类型**不填 width/height（恒 0）**，原判据 `thumb.width.max(thumb.height) >= 2048` 永不成立，「大内嵌直接当母版」从未生效（每张 RAW 预览都白付完整解码），改由 `embedded_long_edge()` 解 JPEG 头取真实长边；`CACHE_VERSION` 4→5 让陈旧偏暗母版失效。手动诊断工具 `cargo run --release -p photo-engine --example raw_brightness_check -- <RAW>`
- **2026-09-18 photo-ui：左右边栏改 Dock + 导入流程补齐**：`crates/photo-ui` 工作区从自绘三栏改为 gpui-kit Dock（`DockArea` + `DockSkin`，新增 `views/dock_panels.rs`）——左停靠区（文件树/批量操作）、右停靠区（信息/调整）、中央主视图；边缘可拖宽、Ctrl+[ / Ctrl+] 折叠、宽度 350ms 去抖写回 `AppConfig.leftPanelWidth/rightPanelWidth`，`set_locked(true)` 锁重排不锁拖宽。导入弹窗从占位实现补齐（新增 `state/import.rs`）：可移动盘/浏览选源 → 扫描 → 目标根目录 + 4 种子目录模式 + 重命名模板 → 复制/移动 → 干跑计划预览 → 进度 → 全成功自动关闭并重扫结果目录。无头冒烟 `XDG_CONFIG_HOME=/tmp/ptlease-config xvfb-run -a cargo run -p photo-ui --example lease_smoke` 15 项全过；修复 7 个弹窗的滚动穿透（遮罩缺 id + occlude，滚轮会落到主视图）

- **2026-08-12 堆叠显示改造（A+E）**：网格堆叠从「×N 徽标循环点击」改为 cell 底部成员缩略图带（点击直达激活+选中，长连拍横向滚动），新增语义徽标区分同画面多格式（Copy 蓝）/连拍多帧（Layers 橙），连拍徽标仅在单成员组显示避免重复；新增 Q/E 组内切换激活成员（网格态）；修复 `openPath` 同目录早退导致目录为空（mock 无后端自动扫描/启动自愈后扫描失败）时无法重扫的死路
- **2026-08-10 迁移 wave 1-3**：Tauri v2 迁移（计划见 git 历史 `docs/tauri-migration-plan.md`）；specta 真实绑定导出（bin 绕开 harness 0xc0000139）；启动自愈（自动恢复目录事件早于挂载）；主题默认 Light；mock 层 batchOpExecute detached `this` 修复
- 历史（旧版时代，引擎层均保留）：copy_recognitions_to 索引错位修复、批量操作 ADR 0006 重构（筛选驱动）、全分辨率 DCT 降采样、RAW 母版缓存、Worker panic 兜底（前端 store 状态机继承）、OTHER 格式徽标、调整功能 ADR 0007（无 crop）
