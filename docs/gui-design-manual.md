# Photo Tool GUI 设计手册（框架无关）

> 用途：把 ftpt 的界面**照着重做一遍**——用 GPUI / Qt / egui / 任何 GUI 框架。
>
> 本文只描述**与框架无关的契约**：结构、状态模型、算法公式、交互语义、视觉令牌、异步与事件协议。
> Vue/DOM/CSS 的实现细节（组件名、Tailwind 类、reka-ui 行为）一律剥离，只保留"必须成立的行为"。
>
> 三份文档的分工：
>
> | 文档 | 内容 |
> |---|---|
> | `CONTEXT.md` | 领域术语（Capture / 堆叠 / 画面 …） |
> | `docs/adr/` | 架构决策 |
> | **本文** | **界面与交互的可移植规格** |
>
> 基线：本手册成文时的参考实现是 Tauri v2 版（`crates/photo-tauri/`，**已于 2026-09-18 删除**）；
> 当前实现是 GPUI 版 `crates/photo-ui/`。行为契约以本文为准，实现与本文冲突时改实现，或顺手改本文。

---

## 0. 怎么用这本手册

移植按这个顺序读，每一步都能独立验收：

| 步骤 | 读 | 交付物 |
|---|---|---|
| 1. 定骨架 | §1 §2 §6 | 窗口外壳 + 三栏 Dock 布局 + 双区主题令牌跑起来 |
| 2. 定状态 | §3 §4 | 纯函数层（筛选/排序/分组/选优/缩放数学）+ 可测 |
| 3. 接后端 | §7 §8 附录 A | 扫描 → 网格显示照片，图片管线通 |
| 4. 接交互 | §5 §9 §10 | 键位、选择、标记、视图切换全通 |
| 5. 补齐 | §9.9–§9.11 §12 | 弹窗、覆盖层、右键菜单、平台能力 |

**唯一不可省略的验收**：§5.4 的 `Esc` 优先级链、§5.3 的标记作用域、§8.3 的"生成号 + 取消"三件套。
这三处错了会**误删用户照片**或**把旧目录的元数据写到新目录**，其余都可以后补。

---

## 1. 设计立场

一句话：**键盘优先、高密度、双区校准暗房下照片是屏幕上唯一高亮的观鸟选片（culling）工作台。**

| 立场 | 具体约束（可验收） |
|---|---|
| **键盘优先** | 每一条鼠标路径都有一个等价键位，且两者调用**同一个动作函数**，不允许两套代码 |
| **双区校准、照片是唯一高亮** | **Zone A 校准画布区**（网格 / 预览 / 幻灯片 / 裁片 / 导入 / 标本墙）严格保持 `chroma = 0`（`R == G == B`）校准中性灰，杜绝羽色同时对比色偏；**Zone B 工作台壳体区**采用低彩度深岩暗房 / 宣纸石纹表面，全界面只有一个 accent 强调色驱动主动作与选中态 |
| **高密度、克制精密** | 基准字号 `14px`、最小可见字号 `12px`（零 `<12px` 碎片小字）；统一 `0.5px` 发丝边框（`theme::BORDER_WIDTH`）、零左彩条、零中点分隔符、零 `backdrop-filter` 模糊；顶栏 `40px` / 状态栏 `24px` |
| **筛选驱动操作** | 一切批量动作（文件操作/重命名/导出/识别范围）的对象 = **当前筛选结果**；无激活筛选时批量操作**直接禁用**（提供显式解锁逃生门） |
| **单一事实 + 乐观更新** | 扫描结果一次下推为前端权威副本；标记先改本地、失败回滚；引擎全同步、后台执行器驱动进度 |
| **不重复造原生** | 窗口控制、缩放热区、系统目录对话框、剪贴板、打开外链一律走平台 API；所有次级交互采用居中模态弹窗、内联展开区块或紧凑 Popover（禁用侧滑抽屉） |

**世界隐喻**：Modern Birding & Wildlife（双区色彩架构，§6）——Zone A 严格零彩度暗房画布承托照片，Zone B 锚定深岩暗房（Obsidian Slate Dark）与自然史标本宣纸（Archival Herbarium Light），配林苔等自然生态强调色与 `0.5px` 光学发丝线。

---

## 2. 界面结构

### 2.1 解剖图

```
┌────────────────────────────────────────────────────────────────────────────┐
│ Header    40px  左:左栏/导航/面包屑/收藏/SD标 │ 中:图库/预览/名录 │ 右:AI识别/导入/显示/熄灯/右栏/设置 │
│ （标题栏默认由系统提供，不占应用布局；仅客户端装饰时自绘 34px，0.5px 底线，见 §2.5） │
├──────────────┬───────────────────────────────────────────┬─────────────────┤
│ LeftPanel    │  FilterBar Row 1 (仅网格态, 36px)          │ RightPanel      │
│ 文件树/批量   │  [条件激活筛选芯片 + 2行展开高级筛选]       │ 信息/调整/校核/保存│
│ 200–480px    │  ActionBar Row 2 (仅网格态, 34px, 左对齐)  │ 240–480px       │
│ 默认 200px   ├───────────────────────────────────────────┤ 默认 268px      │
│              │  PhotoGrid / PhotoPreview(+胶片条) /       │                 │
│              │  Slideshow / Species Atlas (名录)          │                 │
├──────────────┴───────────────────────────────────────────┴─────────────────┤
│ StatusBar 24px  目录路径 | 总数/已选/堆叠或SD标/待复核直达 | 任务进度/提示/地区+就绪 │
└────────────────────────────────────────────────────────────────────────────┘
```

> 历史演进：原 `40px` 左活动栏（`activity_bar.rs`）与 `34px` 独立来源栏（`source_bar.rs`）已退场并整合进统一 `40px` 顶栏与 `filter_bar.rs` 独立动作栏，为 `1366×768` 宽屏直接释放 `40px` 水平与 `34px` 垂直视口空间（双栏全开时中央仍保有 `898px`）。

根容器：占满屏幕、纵向 flex、`overflow: hidden`；客户端装饰时窗口描边 `0.5px`、`6px` 圆角，**最大化时去圆角去边框**。

### 2.2 尺寸表

| 区域 | 尺寸 | 备注 |
|---|---|---|
| 标题栏 | 系统提供 | 服务端装饰时不占应用布局；客户端装饰时自绘 `34px`（`0.5px` 底发丝线） |
| 统一顶栏 | `40px` | 三段布局，`0.5px` 底发丝线，`1366×768` 零换行零溢出 |
| 左栏 | `200–480px`，默认 `200px` | 拖把手在**右缘**，`col-resize`；单行设备卡严格适配 `200px` |
| 右栏 | `240–480px`，默认 `268px` | 拖把手在**左缘**；四 Tab（信息/调整/校核/保存），默认激活「信息」 |
| 筛选栏 + 动作栏 | Row 1 `36px` + Row 2 `34px` | 仅网格视图 + 已打开目录时渲染；两行严格分离，均有 `0.5px` 底线 |
| 状态栏 | `24px` | `0.5px` 顶线，三段式，竖向发丝分隔，等宽数字，零中点 |
| 网格行高 | `5 + thumb_edge + 46` | 顶部 `5px` 堆叠台阶槽 + 正方形缩略图槽（`fit_thumbnail` 等比适配）+ `46px` 双行标本脚；行/列距 `12px`，容器内边距 `12px` |
| 胶片条 | `80px` + 独立自绘滚动条 | 仅预览态，`0.5px` 顶线，帧宽 `96px`、间距 `6px`、内边距 `8px` |

### 2.3 面板宽度持久化

宽度写配置 `AppConfig.leftPanelWidth`（默认 `200`，钳制 `200–480`）/ `rightPanelWidth`（默认 `268`，钳制 `240–480`；旧配置 `<240` 读取时平滑升至 `240`）。
GPUI 版由 Dock 停靠区尺寸承担（`DockPlacement::Left/Right`）：拖宽实时改内存、**350ms 去抖**后落盘。

> ⚠️ 历史：Tauri 版前端走本地存储与后端配置字段双轨；GPUI 版已统一为**只跟随配置文件**。
> `right_panel_visible` 仍未使用。

### 2.4 显示 / 隐藏

| 操作 | 键位 | 入口 |
|---|---|---|
| 左栏 | `Ctrl+[` | 统一顶栏最左侧 `PanelLeft` 图标按钮 |
| 右栏 | `Ctrl+]` | 统一顶栏右侧 `PanelRight` 图标按钮 |

隐藏用**保留状态**的方式（不销毁实例）：目录列表、批量表单、滚动位置、tab 选择都不丢。

### 2.5 窗口装饰与标题栏

默认**请求系统装饰**（`WindowDecorations::Server` + `titlebar.title`）：合成器支持时
标题栏由系统绘制，应用不再占高度、也不重复画一遍窗口按钮。
合成器不支持时 gpui 会回落客户端装饰——此时才自绘 `34px` 标题栏（`0.5px` 底部发丝线），下表能力必须全部具备。

| 能力 | 做法 |
|---|---|
| 拖拽窗口 | 标题栏整体作为拖拽区（子元素也可拖，按钮除外） |
| 双击最大化 | 标题栏双击 → 切换最大化 |
| 窗口按钮 | 最小化 / 最大化⇄还原 / 关闭；关闭按钮 hover 用 destructive 底色 |
| 最大化状态同步 | 查询一次 + 订阅 resize 事件双向同步 |
| 八向缩放热区 | 4 边 + 4 角；边 6px 厚（两端各留 12px 避开圆角），角 8px 见方；**最大化时整体隐藏** |
| 首次渲染兜底 | 主题接管前按**亮色**渲染（内联底色），避免白屏闪烁 |

---

## 3. 状态模型

### 3.1 唯一事实

**后端权威副本**（打开目录后一次性下推，前端持有全量）：

```
CaptureMeta {                        // 每图片文件一条；扫描不配对
  index, baseName, primaryPath, primaryFormat,
  fileSize?, dateTaken?, extensions[],
  cameraMake?, cameraModel?, lens?, exposureTime?, fNumber?, iso?, focalLength?,
  imageWidth?, imageHeight?, gpsLat?, gpsLon?, focusPoint?,
  rating, colorLabel, flag?, keywords[],
  birdName?, birdConfidence?, recognitionStatus?, birdBbox?, eyeSharpness?
}
```

**前端状态分三类**，移植时严格区分，否则会写出互相打架的双份状态：

| 类别 | 内容 | 变更方式 |
|---|---|---|
| 权威副本 | `items: CaptureMeta[]`、`directory`、缩略图版本号 | 扫描/重扫/回滚时整体替换 |
| 纯派生（零 IPC） | 筛选结果下标、排序、堆叠组、连拍组、选中集、缩放平移、可见行 | 由权威副本 + 用户输入同步算出 |
| 任务状态机 | 扫描 / 识别 / 批量 / 导出 / 重复检测 | 事件驱动 + 哨兵位 |

### 3.2 派生管线（顺序不可换）

```
items
  └─ filterCaptures(criteria)          → 通过筛选的下标（升序）
       └─ sortBy + sortDirection       → display_order（稳定排序）
            └─ groupStacks / groupByTime / singles  → StackGroup[]（网格显示项）
            └─ computeBurstGroups       → 连拍组映射（仅 size ≥ 2 登记）
            └─ pickBestFrame（每组）     → 最优帧路径集合
```

**关键不变式**：
- 方向键、`Shift` 范围选择、`Ctrl+A` 全选、批量操作的对象**全部基于 display_order**，不是原始 `items` 顺序。
- 堆叠只影响**显示层**，不影响选中集：选中集存的是 `items` 下标。

### 3.3 视图状态机

`view ∈ { grid, preview, slideshow, stats }`，另有一个独立的 `mapOverlay: bool`。

| 视图 | 渲染 | 说明 |
|---|---|---|
| `grid` | 网格 + 筛选栏 | 默认态、空态落点 |
| `preview` | 单图 + 胶片条 | 缩放/平移/叠加层 |
| `slideshow` | 3s 自动播放 | 进入前视图记在 `viewBeforeSlideshow` |
| `stats` | 全局鸟种索引 | 退出固定回网格 |

**渲染用显式条件链而非 else 链**（空态包裹在过渡里会打断链式渲染）：

```
Stats → 空态(无目录) → Slideshow → Preview → Grid
```

优先级：统计与空态最高；无目录时非统计视图一律落到空态（居中图标 + "打开目录"按钮）。

**转移表**：

| 从 → 到 | 入口 |
|---|---|
| grid → preview | `G` / 双击 cell / 顶栏 `预览` 段 / 右键「在预览中打开」 / `C`（双图对比自动切预览） |
| preview → grid | `G` / `Esc` / 底部 HUD「图库 G」 / 顶栏 `图库` 段 |
| grid / preview → slideshow | `S`（从当前选中张在筛选序中的位置开始） |
| slideshow → 来源视图 | `Esc` / `G`（还原 `viewBeforeSlideshow`） |
| 任意 → stats（名录） | `T` / 顶栏 `名录` 段 |
| stats → grid | `Esc` / `G` / 顶部「返回图库」 |
| 任意 → 地图 | `M`（全屏浮层，**不改变 view**） |

`G` 是**唯一"切换"语义键**：网格/预览间切换；在幻灯片/统计态则退回网格。

### 3.4 缩放入口状态

| 状态 | 值 | 含义 |
|---|---|---|
| `zoom` | `1` | 适应窗口（fit） |
| `zoom` | `0` | 1:1（显示尺寸 = 原图像素，**图源切全分辨率**） |
| `zoom` | 其他 | 相对 fit 的倍率 |

滚轮/±键步进 **×1.25**。百分比显示相对**原图自然尺寸**（不是相对 fit），
否则"适应"与"1:1"都会显示 100%。

**滚轮优先级**（用户报「单张视图下不能用鼠标滚轮滚动图片」）：图片显示尺寸溢出视口时，
滚轮改**滚动**图片（纵向；按住 Shift 横滚，横向不溢出时回落到纵向；触控板的横向分量直接生效），
到边缘按显示尺寸钳住。图片完整可见（适应窗口、或比视口小）时没有可滚动的方向，滚轮**回退成缩放**
——滚轮不该是死的。`Ctrl/Cmd + 滚轮` 始终缩放；`=`/`-` 键与工具条 ± 仍是无修饰的缩放入口。

已知偏差：下面的「滚轮缩放锚在光标位置」在 GPUI 前端**尚未实现**（缩放走容器中心，
纯函数 `pan_after_cursor_zoom` 已有单测但未接线）。这是滚轮改为「优先滚动」之后剩下的放大锚点问题。

---

## 4. 纯算法规范

这一层是**移植的第一优先**：无 IO、无 UI 依赖、可单元测试。
下面给出语义与边界；实现语言不限，但边界必须逐条对齐。

### 4.1 筛选 `filterCaptures(items, criteria) → number[]`

`FilterCriteria` 字段与语义（全部为"未设 = 不限制"）：

| 字段 | 语义 | 边界 |
|---|---|---|
| `formatFilter: ImageFormat?` | 格式精确匹配（大小写归一） | **RAW 是通配语义**：真实数据 `primaryFormat` 存的是扩展名（`NEF`/`CR3`/`ARW`），不是字符串 `RAW`；芯片值为 `RAW` 时匹配任意非标准格式，带具体扩展名时精确匹配 |
| `taxonNames: string[]` | 命中任一即保留（**多主体：任一主体的展示名命中即可**） | 空 = 不限 |
| `dateFrom` / `dateTo` | 闭区间，比较 `YYYY-MM-DD` | `dateTaken` 为 null 且设了区间 → **排除**；有值但解析失败 → **保留**（历史实现无 else 分支，保持一致） |
| `minRating: Rating?` | **≥ N** 语义 | `None` = 0，不满足 ≥1 |
| `colorLabel: ColorLabel?` | 精确匹配 | — |
| `flagFilter: Flag?` | 精确匹配 Pick/Reject | — |
| `unflaggedFilter: bool` | 只显示无旗标 | 与 `flagFilter` 互斥 |
| `recognitionFilter` | All / Confirmed / NeedsReview / Unrecognized / **NotRecognized** | `NotRecognized` = **无识别记录**（`recognitionStatus == null`），不是 Unrecognized |
| `isoMin` / `isoMax` | 闭区间 | 无 ISO 且设了区间 → 排除 |
| `focalMin` / `focalMax` | 闭区间，mm | 解析失败 → 排除 |
| `lensFilter: string[]` | 精确匹配 EXIF lens 串 | 空 = 不限 |
| `keywordFilter: string[]` | 命中任一即中 | 空 = 不限 |
| `search_query: string` | 不区分大小写模糊检索（`Ctrl+F` 聚焦） | 同时匹配 `display_name()`、`taxon_name`、`subjects[].display_name`、`lens`、`camera_model`、`keywords`；非空计入 `has_active_filters` |

**焦距解析**：取字符串中**第一个**数值（`"70-200mm"` → 70，广角端）。对鸟类拍摄场景保守且可预期。

**`hasActiveFilters(criteria)`**：任一字段非默认即为真。
**这是批量文件操作的安全边界**——无筛选时批量操作按钮禁用，防全目录误操作。

### 4.2 排序 `compareCaptures(sortBy, a, b) → -1|0|1`

| 键 | 比较 | null 语义 |
|---|---|---|
| `FileName` | `baseName` 小写字典序 | — |
| `DateTaken` | `dateTaken` 字符串序（null → `""`） | 排最前 |
| `FileSize` | 数值 | null → 0 |
| `Rating` | 0–5 数值 | None = 0 |
| `Modified` | 用 `dateTaken` 代理 mtime（桌面端可换真实文件 mtime） | null 排最前 |

降序 = 外层整体反转比较结果（不是各自写一遍降序逻辑）。
排序必须**稳定**（同键保持 display 原序）。

### 4.3 堆叠分组

三种模式，键与组位置规则：

| 模式 | 分组键 | 组位置 | 说明 |
|---|---|---|---|
| `None` | `i-<下标>` | 自身 | 每成员独立成组（渲染路径统一，单成员组无堆叠 UI） |
| `ByFileName` | `<stem>`，跨目录时 `<stem>@<dir>` | 组内成员在显示序中的**最小位置** | 同 stem 因筛选/排序被打散时聚合到最先出现的位置；跨目录同 stem **必须分组**（不是同画面） |
| `ByTime` | `t-<组内最早时间戳>` | 同上 | 相邻时间戳差 ≤ **2000ms** 聚类（与连拍阈值一致）；无时间/解析失败 → 独立单成员组 `x-<下标>` |

**激活成员**（网格显示哪一张）：按主路径**真实扩展名**在优先级表中取最优：

```
jpg > jpeg > png > tif > tiff > gif > webp > bmp > heic > heif > avif
```

全部未命中（纯 RAW 堆叠）→ 回退组内首个成员。用户手动切换后由激活覆盖值接管。

**组键稳定性**：`ByTime` 用最早时间戳而非组序号——筛选变化时若最早帧仍在组内，组 id 不变，激活覆盖不失效。

### 4.4 连拍分组 `computeBurstGroups(items, gapMs = 2000) → Map<下标, {groupId, size, pos}>`

- 按传入顺序（**显示序**）遍历，相邻两项拍摄时间差 ≤ 2000ms 归同组。
- 时间为 null / 解析失败 = 独立单张，**且切断组链**（前后两段即使时间接近也不合并）。
- 只登记 `size ≥ 2` 的组；空输入返回空。

**EXIF 时间解析**：兼容 `2026:06:28 10:15:30` 与 `2026-08-01T10:15:30`；
分隔符不限定；字段越界（13 月）必须**先拦截**——`Date.UTC` 会静默进位。

### 4.5 最优帧 `pickBestFrame(members) → path | null`

确定性全序（并列全部打破，不依赖输入顺序）：

```
1. eyeSharpness 降序（null 视为 -1，垫底）
2. fileSize 降序（null 视为 0）
3. primaryPath 字典序升序
```

`size < 2` 返回 null。`nonBestPaths(group)` = 组内非最优帧路径（保持组序），供"保留最优"批量标 Reject。

### 4.6 缩放 / 平移数学

```
centerOffset(disp, container) = (container - disp) / 2

clampPanAxis(disp, container, pan):
  if disp <= container: return 0            // 小图不允许平移
  center = centerOffset(disp, container)
  return clamp(pan, container - disp - center, -center)

fitScale(cw, ch, iw, ih) = min(cw/iw, ch/ih, 1)   // 小图不放大

panAfterCursorZoom(oldDisp, newDisp, container, pan, cursor):
  // 保持光标下的图像点不动
  oldOrigin = centerOffset(oldDisp, container) + pan
  r = newDisp / oldDisp
  newOrigin = cursor - (cursor - oldOrigin) * r
  return newOrigin - centerOffset(newDisp, container)   // 逐轴独立
```

锚点约定：
- 滚轮缩放 → **光标位置**为锚点
- 工具条 ± 与 `=`/`-` 键 → **容器中心**为锚点
- 平移按显示尺寸钳制（越界回弹）

### 4.7 命名模板 `renderNameTemplate(template, ctx) → string`

占位符 `{name} {species} {date} {seq} {camera}`；未知占位符**原样保留**；
`{date}` 归一为 `YYYYMMDD`（格式不符 → 空串）；`{seq}` 补零 3 位。
结果做文件名清洗：去掉 `/ \ : * ? " < > |` 与控制字符、连续空白折叠、去首尾空白与尾部句点；
渲染后为空 → 回退原名。

### 4.8 网格虚拟化

```
COLS     = gridColumns (2–5)
thumbEdge= floor((contentW - (COLS-1)*GAP) / COLS)       // 外容器 PAD=12, 列距/行距 GAP=12
rowH     = 5 + thumbEdge + 46                            // 5px 顶部堆叠台阶槽 + 正方形缩略图槽 + 46px 双行标本脚
rowStep  = rowH + GAP
```

每个单元格通过 `fit_thumbnail(thumbEdge, (imgW, imgH))` 显式写入等比 `.w().h()` 居中渲染（防止 GPUI `img()` 按原图比例撑破方形框）；选中堆叠卡片底部的 `28px` 成员切换带绝对定位叠在缩略图底缘，不改变行高，保证 `uniform_list` 严格等高。

### 4.9 胶片条虚拟化

```
ITEM_W = 96, GAP = 6, BUFFER = 6
total  = n*ITEM_W + (n-1)*GAP
可见区 = [floor(scrollLeft/step) - 6, ceil((scrollLeft+vw)/step) + 6]
滚动条：thumbW = max(client/total * trackW, 24)     // 自绘 track + thumb，可点击可拖拽
```

---

## 5. 交互契约

### 5.1 选择语义

选中集是**有序、去重**的 `items` 下标数组，外加一个 `anchorIndex`（范围基准 + 方向键焦点）。

| 操作 | 行为 |
|---|---|
| 单击 | 替换为 `[i]`，anchor = i |
| `Ctrl`/`Cmd` + 单击 | 切换 i；插入时保持网格顺序；移除锚点时锚点挪到选中集末尾 |
| `Shift` + 单击 | 以**显示序区间**替换选中集，anchor 不变（锚点不在筛选结果内则退化为单击） |
| `Ctrl+A` | 全选**当前筛选结果**（不是全部 items） |
| `Ctrl+D` | 清空 |
| `←` / `→` | 移动一个**堆叠组**（折叠为单选），`Home`/`End` 首尾组 |
| 主选中项 | `anchorIndex ?? 选中集末尾`（右栏与预览读它） |

`Shift` 范围**必须走显示序**：直接填 `items` 下标区间会把中间被筛掉的隐藏项一起选中，
之后 Delete / 标记会误伤它们。

### 5.2 标记写入（乐观更新）

```
mutateOptimistic(paths, apply, remote):
  prev = 快照受影响项
  items = items.map(受影响项 → apply)      // 先改本地，UI 立刻响应
  try { await remote() }                   // 调后端
  catch { items = prev }                   // 失败回滚
```

评分 / 色标 / 旗标 / 关键词四类共用同一骨架。
删除（回收站，**无确认**）走删除命令 + 全量重扫 + 清空选中；若删的是当前预览图则一并退出预览。

### 5.3 标记键作用域 `markPaths()`

评分/色标/旗标/删除**共用同一目标解析**，避免幻灯片模式误伤未显示的项：

```
幻灯片态 → 当前显示张
其余     → 选中集
```

判定依据是**视图状态**（而非某个 active 字段），退出后立即恢复选中集语义。

### 5.4 `Esc` 优先级链（命中即返回，一次 Esc 只关一层）

对应 `AppState::handle_escape()`：

```
0.  右键菜单打开          → 关菜单（最顶层优先消费）
0b. 顶栏「显示」浮层打开   → 关浮层（viewing_popover_open = false）
1.  地图浮层打开          → 关地图
2.  弹窗打开              → 关弹窗（导入弹窗自行走四层 Esc 链；重复检测进行中同步置取消令牌）
3.  识别进行中            → 取消批量识别并清理框选叠加
3a. 裁切模式（CropOverlay） → 取消进行中拖拽/旋转/拉直（还原起拖草稿） → 关闭自定义比例输入框 → 关闭拉直尺 → 退出裁切模式并放弃未确认草稿
3b. 框选状态              → 取消进行中拖拽（CancelDrag）或清除已画框（ClearBox）
3c. 主体校核退出链        → 关名录搜索 → 取消主体删除确认 → 退同种聚合墙 → 退 SubjectReview 焦点
3d. 关灯模式开启          → 退出关灯（恢复 LightsOutMode::Off，保留当前视图）
4.  幻灯片态              → 退出幻灯片（还原 viewBeforeSlideshow）
5.  鸟种名录/统计态        → 返回图库网格
6.  单图预览态            → 返回图库网格
```

以上均未命中且处于多选态时，按 `Esc` 收束为单选（保留首项）。

### 5.5 键位解析规则

1. 焦点在文本输入/可编辑区时，**全局键位不触发**（用户输入优先）。
2. 修饰键**精确匹配**：绑定未声明的修饰键不检查；`Ctrl+B` 与 `Ctrl+Shift+B` 用 `shift:false/true` 区分三态。
3. 键名规范化：方向键 → `left/right/up/down`，`Escape` → `escape`，`F5` → `f5`，字母统一小写。
4. 命中即**吞掉事件**（阻止默认行为：滚动/全选/刷新）；无匹配不拦截。
5. 独立键位上下文隔离：`PhotoBrowser`（常规浏览选片）、`CropOverlay` / `CropOverlayInput`（裁切与拉直全舞台上下文：`R`/`Enter` 确认、`Esc` 逐级取消、`O`/`Shift+O` 构图参考线与方向、`X` 翻横竖、`A` 锁比例、`H` 参考线显隐、`Ctrl+Alt+R` 重置、`Ctrl+Z` 优先还原未确认草稿）、`SubjectReview`（右栏校核激活，数字键 `1`–`5` 直接改判候选物种不触发评星）、`SubjectReviewSearch`（名录搜索）、`ImportDialog` / `ImportGrid`（三栏导入工作区）、`PhotoModal`（模态弹窗）。

### 5.6 键位总表

**导航与视图**

| 键 | 动作 | 生效范围 |
|---|---|---|
| `←` / `→` | 上一个 / 下一个 | 网格/预览 = 堆叠组间；幻灯片 = 切张；校核 = 上/下一主体 |
| `Home` / `End` | 首 / 末 | 堆叠组 / 列表首尾 |
| `Q` / `E` | 堆叠内上一个 / 下一个成员 | 网格态（预览底部 HUD 提供同义点击切换） |
| `G` | 图库网格 ⇄ 单图预览 | 幻灯片/名录态 → 退回网格 |
| `S` | 进入 / 退出幻灯片 | 从当前选中张开始 |
| `空格` | 幻灯片暂停 / 继续 | 仅幻灯片态（导入网格态用于勾选切换） |
| `T` | 鸟种名录（Species Atlas）进入 / 退出 | 全局 |
| `M` | GPS 地图 进入 / 退出 | 全屏浮层 |
| `=` / `-` | 放大 / 缩小（×1.25） | 单图预览 |
| `C` | 双图并排同步对比模式开关（`ToggleCompare`） | 网格自动切预览并配对多选第 2 张或相邻帧；再按退出 |
| `Z` | 主体框放大居中（占视口 70%，角落主体收边不越界） | 网格自动切预览；无检测框时只提示不动画面 |
| `L` | 关灯模式三态循环：正常 → 暗光（黑幕压暗）→ 全黑关灯（纯黑隔绝）→ 正常 | 全局（不重排布局、画布同步压黑、悬停唤醒、`Esc` 直退） |
| `Ctrl+F` | 聚焦检索框（`FocusSearch`） | 名录态聚焦名录搜索，其余切图库并聚焦筛选栏搜索框 |
| `Esc` | 取消 / 关闭 | 按 §5.4 优先级链 |

**标记（作用于 `markPaths()`）**

| 键 | 动作 |
|---|---|
| `1`–`5` / `0` | 评分 1–5 星 / 清除评分 |
| `6` `7` `8` `9` / `Ctrl+6` | 色标 红 / 黄 / 绿 / 蓝 / 紫 |
| `P` / `X` / `U` | 旗标 入选 / 淘汰 / 清除 |
| `K` | 连拍选优：非最优帧标 Reject（带确认弹窗） |
| `Delete` / `Backspace` | 打开移至回收站确认弹窗（确认后执行，支持 `Ctrl+Z` 恢复） |

**识别、校核与叠加**

| 键 | 动作 |
|---|---|
| `B` / `Ctrl+B` / `Ctrl+Shift+B` | 识别当前所选 / 识别全部未识别 / 重新识别全部 |
| `R` | 进入 / 确认退出 Lightroom 级裁切与拉直模式（`CropOverlay`，首次按 `R` 自动切入单图预览） |
| `O` / `Shift+O` / `H` / `A` / `X` / `Ctrl+Alt+R` | 仅 `CropOverlay`：8 套构图参考线循环 / 方向翻转 / 显隐策略 / 比例锁定 / 横竖方向翻转 / 重置裁切 |
| `Shift+R` | 打开右栏「校核」Tab 并切入 `SubjectReview` 独立上下文（自动聚焦首个待复核主体） |
| `1`–`5` / `Enter` / `/` / `N` / `P` / 双击 `Delete` | 仅 `SubjectReview` 上下文：采纳 Top-5 候选 / 确认当前主体 / 名录搜索 / 下或上一待复核照片 / 删除当前主体 |
| `V` | 检测框叠加（`theme::semantic_colors` 语义着色） |
| `F` | 相机 AF 对焦点光学准星叠加（预览态） |
| `O` | 高光/阴影剪切警告叠加（预览态） |
| `\`（按住） | 实时对比调整前原图（预览态） |
| `[` / `]`（`Shift` 粗调） | 曝光微调 `±0.3 EV`（`Shift` 为 `±0.9 EV`） |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | 复制 / 粘贴色调调整参数（仅 7 项色调，保留目标图裁切；右栏另设独立「复制裁切 / 粘贴裁切」） |

**选择 / 面板 / 文件**

| 键 | 动作 |
|---|---|
| `Ctrl+A` / `Ctrl+D` | 全选当前筛选结果 / 取消选择 |
| `Ctrl+C` | 复制当前照片原字节与路径到剪贴板 |
| `Ctrl+Z` | 撤销最近一次操作（文件移动/复制/重命名/回收站、调整与识别校核） |
| `Ctrl+[` / `Ctrl+]` | 切换左 / 右 Dock 停靠栏 |
| `Ctrl+O` / `Ctrl+Shift+I` | 打开文件夹 / 打开三栏导入工作区 |
| `Ctrl+E` / `Ctrl+Shift+S` | 打开导出弹窗 / 触发右栏「保存」开始复制 |
| `F5` / `Ctrl+,` | 按当前视图模式重扫目录 / 打开设置弹窗 |

**设计约定**：单字母动作 `G/C/S/T/M/V/F/O/K/Z/L/R`；`B` 是唯一三态修饰键；
方向键语义随视图变化但**始终是"当前位置的相邻"**；`Delete` 统一走确认框防误删；
`Z`/`L`/`C` 属「显示人机工程」组：均在不改写文件的前提下改变观看方式，误按零破坏。

---

## 6. 视觉系统（双区色彩架构：Modern Birding & Wildlife）

> 落点：`crates/photo-ui/src/theme/`（`material.rs` HCT/CAM16 色彩引擎、`scheme.rs` 双区方案与 4 套预设、`mod.rs` gpui 令牌映射、`BORDER_WIDTH`、`semantic_colors`、`viewing_canvas_style`）。
> 默认主题为深色暗房（`Theme::Dark`），默认强调色为 `林苔 #4e7a5b`（`photo_config::DEFAULT_ACCENT_HEX`），默认画布背景为 `ViewingBackground::FollowTheme`。

### 6.1 立场（双区色彩架构）

将工作台外壳与校准画布从色度职责上彻底分离：

- **Zone A 校准画布区（严格 `chroma = 0`，`R == G == B`）**：网格底板、单图预览舞台、幻灯片、胶片条槽位、校核裁片框、导入审阅与物种标本墙。确保翠鸟羽蓝、白鹭羽白与林鸟暖棕不产生同时对比色偏。
- **Zone B 工作台壳体区（低彩度矿物深岩 / 自然史宣纸石纹）**：顶栏、左右 Dock 侧栏、筛选与动作条、右检查器、状态栏、鸟种名录档案与居中模态弹窗。暗色锚定 **Obsidian Slate**（`#151716`–`#202423`），浅色锚定 **Archival Herbarium**（`#F2F1EC`–`#FFFFFF`），**绝不被任何强调色染浊**。
- **彩色严格收敛**：强调色仅驱动主动作按钮、选中描边、选中轻底容器、进度条、滑杆与焦点环；领域语义色由 `theme::semantic_colors(cx)` 统一输出，严禁视图内硬编码彩虹杂色。
- **全局统一 `0.5px` 发丝线**：`theme::BORDER_WIDTH = px(0.5)` 覆盖全界面（顶栏、侧栏、筛选/动作条、右检查器、状态栏、名录、右键菜单与全部 8 个弹窗），彻底取代旧 `1px` 边框与左侧 `2px` 竖彩条。

生成管线：seed `#RRGGBB` → 优先命中 3 套手工精调自然生态预设（林苔 / 翠羽 / 暖岩），其余走 HCT（CAM16 色相 / 彩度 + CIE L\* 明度）自动求解（`chroma < 8` 单色退化如 `极简墨白 #111111`，彩色 seed 钳制在 `28–48`）→ 亮/暗两套 gpui-component `ThemeConfig`，运行时注册进 `Theme` 并 `Theme::change` 即时切换。

### 6.2 4 套命名强调色预设与自定义 HCT 规则

`scheme.rs::ACCENT_PRESETS` 定义 4 套预设，第一项为默认 `DEFAULT_ACCENT`：

| 预设名 | Seed Hex | Dark `primary` / `on_primary` | Light `primary` / `on_primary` | 定位说明 |
|---|---|---|---|---|
| **林苔**（默认） | `#4e7a5b` | `#7cb88e` / `#0e1f14` | `#356645` / `#ffffff` | 精调高对比自然生态绿，默认强调色 |
| **翠羽** | `#2e7d8b` | `#66bcc9` / `#091e22` | `#1f6b78` / `#ffffff` | 精调湿地质感蓝绿 |
| **暖岩** | `#b87d3b` | `#dba35c` / `#241606` | `#945f1f` / `#ffffff` | 精调林地暖岩琥珀 |
| **极简墨白** | `#111111` | N94 / N10 | N12 / N100 | 单色退化（`chroma < 8`），纯黑白高对比 |

- **自定义 `#RRGGBB` seed**：通过 `material.rs` HCT 色调板生成，Dark 取 `primary=74 / on_primary=12 / hover=82 / active=64`，Light 取 `primary=38 / on_primary=100 / hover=32 / active=24`，全量兼顾 WCAG AA 对比度。
- **选中容器 `selection`**：取 `primary` 叠加柔和透明度（Dark `0x24` 约 14% / Light `0x1a` 约 10%），叠在 Zone B 壳体上不刺眼。

### 6.3 Zone B 壳体令牌映射（`theme/mod.rs`）

| gpui-component key | Dark（Obsidian Slate） | Light（Archival Herbarium） | 用途 |
|---|---|---|---|
| `background` | `#151716` | `#f2f1ec` | 应用外层底板 |
| `title_bar` / `sidebar` / `status_bar` | `#1a1d1c` | `#f9f8f4` | 顶栏 / 左右侧栏 / 状态栏常驻壳体 |
| `list` / `table` / `accordion` | `#1a1d1c` | `#f9f8f4` | 列表与面板主面 |
| `popover` / `button` / `tab_active` | `#202423` | `#ffffff` | 弹窗 / 悬浮浮层 / 激活分段滑块 |
| `muted` / `group_box` / `skeleton` | `#202423` | `#eae8e1` | 次级容器与占位 |
| `secondary` | `#202423` | `#f2f1ec` | 次级按钮底 |
| `secondary_hover` / `accent` / `list_hover` | `#272c2a` | `#e8e6df` | 悬停底 |
| `secondary_active` / `button_active` | `#2e3532` | `#dddbd2` | 按压态 |
| `tab_bar` | `#121413` | `#eae8e1` | 内嵌轨道 / 直方图槽 / 分段底槽 |
| `list_head` / `table_head` | `#181b1a` | `#f2f1ec` | 表头与分组头 |
| `list_even` / `table_even` | `#1c201f` | `#f6f5f0` | 斑马纹行 |
| `foreground` | `#ecefed` | `#1f2220` | 主正文与物种中文名 |
| `muted_foreground` / `tab_foreground` | `#959e99` | `#636864` | 弱化文字 / 拉丁学名 / 键值键名 |
| `border` / `window_border` | `#282d2b` | `#dcdad2` / `#d1cec4` | `0.5px` 发丝边框 |
| `table_row_border` | `#222725` | `#e5e3db` | 行间柔和分隔 |
| `input` | `#363d3a` | `#c5c2b8` | 输入框描边 |
| `slider_bar` / `switch` | `#303734` / `#343b38` | `#d6d3ca` / `#cbc8be` | 滑杆轨与开关底 |
| `scrollbar_thumb` / `hover` | `#3c4440` / `#505a55` | `#c2bfb5` / `#9f9c92` | 细滚动条滑块 |
| `overlay` | `#0a0b0bad` | `#1416146b` | 居中模态遮罩 |
| `primary` / `ring` / `caret` / `progress_bar` / `slider_thumb` | accent | accent | 强调色落点 |
| `selection` / `list_active` / `drop_target` | `primary@14%` | `primary@10%` | 选中轻底容器 |

### 6.4 Zone A 校准中性画布（5 档 `ViewingBackground`）

只作用在**照片承托画布**（主网格、单图预览、幻灯片、导入审阅、校核裁片、名录标本墙），与 Zone B 壳体解耦；通过 `theme::viewing_canvas_style(bg, cx)` 输出成套对比度前景与槽位色：

| 档位 | 底色 Hex | 槽位 `tile_well` | 画布前景 `ink` / `ink_muted` | 说明 |
|---|---|---|---|---|
| `FollowTheme`（默认，Dark） | `#121212` | `#191919` | `#ececec` / `#9a9a9a` | 严格 `R == G == B` 零彩度深灰 |
| `FollowTheme`（默认，Light） | `#eaeaea` | `#dfdfdf` | `#1c1c1c` / `#5e5e5e` | 严格 `R == G == B` 零彩度浅灰 |
| `Black` | `#000000` | `#0a0a0a` | `#ededef` / `#98989e` | 纯黑暗房，检视高光边缘 |
| `Charcoal` | `#121317` | `#191a20` | `#ededef` / `#9898a0` | 深炭灰，日常暗房基准 |
| `MidGray` | `#2a2c33` | `#32353d` | `#f0f0f2` / `#b2b4bc` | 中灰，检视亮部层次 |
| `Gray18` | `#777777` | `#6c6c6c` | `#ffffff` / `#e4e4e8` | 18% 中性灰，对比整体曝光 |

- 关灯模式（`L`）采用三态循环 `LightsOutMode`（`Off → Dim → Blackout → Off`），通过覆盖四周壳体的**纯黑暗房遮罩**（`lights_out_overlay` / `lights_out_chrome` / `PhotoDockRenderer::render_dock`）与悬浮 HUD 退让（`lights_out_floating`）实现：
  - 暗光态（`Dim`）四周叠加纯黑幕布（深色主题 `0.82` / 浅色主题 `0.90`），全黑态（`Blackout`）叠加 `1.0` 纯黑，**不重排布局、画布像素尺寸纹丝不动**；
  - 完整覆盖自绘标题栏、顶栏、左右 Dock（含标签头、折叠按钮、分隔线与正文）、筛选/动作栏、胶片条、对比条与状态栏，彻底消除漏光；
  - 照片画布由 `viewing_canvas_style_for` 同步压入零彩度暗房底（`Dim` `#0b0b0b` / `Blackout` `#000000`），悬浮 HUD 自动切至暗房色板（`Dim` `0.18` / `Blackout` `0.0`），鼠标移入任一被压暗壳体或悬浮 HUD 立即清晰唤醒（Hover Peek）；
  - 切档时画布正上方浮现 `1.6s` 极简深色浮标提示，`Esc`（§5.4 第 `3d` 优先级）可直接退出关灯而不离开当前预览/幻灯片视图。

### 6.5 圆角 / 密度 / 投影与硬性纪律

- 基准字号 `font_size = 14px`，全界面最低可见字号 `12px`（`text_xs`，严禁 `< 12px` 小字）。
- 三语境字体：无衬线 UI 字体（系统可配）+ 等宽数字遥测（`mono_font_family`，EXIF/相似度/计数/日期）+ 斜体拉丁双名法学名（`.italic()`）。
- 圆角收敛：`radius = 4px`（按钮/输入框/分段/芯片/内嵌盒）、`radius_lg = 6px`（居中弹窗/右键菜单/悬浮 HUD/显示浮层）、`2px`（照片缩略图/胶片帧/裁片）。
- 边框与表面：全局统一 `0.5px`（`theme::BORDER_WIDTH`），表面平铺（`shadow: false`），**严禁卡片或列表行左侧竖彩条**；仅顶层弹窗/浮层/菜单（`overlay_shadow()`）和悬浮 HUD（`floating_toolbar_shadow()`）保留克制投影，**严禁 `backdrop-filter` 模糊**。
- 文本纪律：所有可见 UI 字符串**严禁使用中点分隔符**（统一改用间距、`0.5px` 竖向发丝线或 `/`）。

### 6.6 主题切换入口与持久化

- **两处同步入口**：顶栏右侧 `显示` 快捷 Popover（明暗 / 4 套强调色 / 5 档画布背景 / 堆叠 / 子目录 / SD RAW / 自动前进 / 熄灯）与设置弹窗「通用设置」页（4 套命名预设卡片 + 自定义 `#RRGGBB` 输入）。
- **持久化**：`AppConfig.theme`（默认 `Dark`）、`AppConfig.accentColor`（缺省或非法值回退 `#4e7a5b` 林苔）、`AppConfig.viewingBackground`（默认 `FollowTheme`）。切换即时重建亮/暗两套 `ThemeConfig` 并刷新窗口，不改变布局尺寸。

### 6.7 语义状态色表（`theme::semantic_colors(cx)`）

亮/暗自适应语义色全部由 `theme::semantic_colors(cx) -> SemanticColors`（纯函数 `semantic_colors_for(dark, primary)`）输出，**禁止在视图代码里硬编码彩虹杂色**：

| 语义字段 | Dark | Light | 用途 |
|---|---|---|---|
| `pick` / `verified` | `#469e6b` | `#2d7a4e` | 入选旗标 / 已确认物种 / 存储卡在线 |
| `reject` | `#d45b56` | `#b83b37` | 淘汰旗标 / 危险动作 / 高光溢出警告 |
| `rating` | `#e0a33a` | `#b97e18` | 评分星级 / 最优帧星标 |
| `review` / `removable_amber` | `#d8963a` | `#b4741a` | 待复核主体与队列 / SD 只读芯片 |
| `bbox_selected` | `theme.primary` | `theme.primary` | 选中主体检测框（2px 实框 + 标签胶囊） |
| `bbox_unselected` | `#469e6b` | `#2d7a4e` | 未选中已确认主体检测框 |
| `bbox_review` | `#d8963a` | `#b4741a` | 未选中待复核主体检测框 |
| `bbox_unrecognized` | `#ffffff8c` | `#ffffffa6` | 未识别主体检测框 |
| `af_reticle` | `#e0a43e` | `#b57812` | 相机 AF 对焦点光学准星 |

- **摄影五色标**（去饱和、亮暗统一常量）：红 `#d45753` / 黄 `#c98e24` / 绿 `#4c9e66` / 蓝 `#4e80ce` / 紫 `#8a6fcf`。
- **通用状态色（`ThemeConfig`）**：`danger`（Dark `#e6766e` / Light `#b83b37`）、`success`（Dark `#63c286` / Light `#2d7a4e`）、`warning`（Dark `#e5ae4e` / Light `#b4741a`）、`info`（Dark `#7eb2eb` / Light `#225ca3`）。

### 6.8 状态表达

| 状态 | 表达 |
|---|---|
| 选中（网格 / 胶片条） | `2px` accent 环（未选中用透明边框占位防抖动）；多选锚点 100%、其余降弱 |
| 淘汰（网格 / 胶片条） | 右上语义红叉 + 图像降至 `opacity: 0.48` |
| 悬浮 | 表面升一档（`accent` / `list_hover`），无卡片投影 |
| 焦点 | `2px` accent 焦点环（`ring`） |
| 当前目录 / 激活列表行 | `selection` 轻底 + `0.5px` `primary.opacity(0.45)` 描边（**零左侧竖彩条**） |
| 禁用按钮 | 降低不透明度并在同行给短原因（如只读卡下「移动」旁注明 `只读卡不可移动`），不靠禁用态 tooltip 解释 |

---

## 7. 图片管线

### 7.1 三档图源（关键设计，决定性能）

图片**不走 IPC 传字节**，而是通过自定义协议/本地路径直接给渲染层：

| 档 | 内容 | 用途 |
|---|---|---|
| `thumb` | 磁盘缓存的网格缩略图 JPEG | 网格 cell、胶片条、预览占位 |
| `master` | 预览母版，长边 2560（含调整参数烘焙） | 预览主图 |
| `full` | 1:1 全分辨率 | 预览在 1:1 时切到此档 |

**缓存策略**：
- 缩略图落盘在**照片目录**下 `.pt/thumbs/`（每文件夹独立，随目录搬移）；
  缓存键 = `hash(格式版本 + 变体 + 路径 + 请求尺寸 + 文件大小)`，文件名 `{:016x}.jpg`。
  **文件大小必须参与键**——同名文件被覆盖（重拍导回）时旧缓存自动失效；
  格式版本常量在解码逻辑修复时递增，一次性废掉全部旧缓存。
- RAW 母版按特殊键存一份；网格缩略图 / 预览 / 全分辨率都从母版派生（不额外落盘）。
- 内嵌 JPEG 长边 ≥ 2048 时**直接用内嵌**作母版，省一次完整解码。
- 常规图优先用 EXIF 内嵌缩略图。

**生成与刷新（GPUI 版 photo-ui）**：扫描成功后启动**缩略图后台生成管线**
(`state::engine_ops::start_thumb_pipeline`)：

1. 按 `display_order`（可见顺序）挑出「磁盘上还没有缩略图」的照片，跳过视频等非图片格式；
2. 3 个并发 worker 共享游标，各自调 `ensure_thumb` 写盘；取消沿用 `scan_cancel`——新扫描即中止旧管线；
3. 每 250ms 回主线程写 `thumb_done / thumb_total` 并 `cx.notify()`；状态栏显示「缩略图 n/m」。

**渲染侧不需要逐张回传图像**：网格每帧都重新查一次缓存路径（`get_cached_thumb_path` 只做一次
`path.exists()`），缩略图落盘后下一次绘制即命中——这是「检查式刷新」，比 Vue 版的
`thumb:ready` + URL 版本号更简单，前提是渲染频率足够（进度通知正好提供了这个节奏）。

### 7.2 预览加载序列（避免模糊与跳变）

```
1. 立刻用 thumb 占位（同显示尺寸/原点），主图淡入覆盖 → 无布局跳变
2. 同时请求 master
3. master 到达 → 200ms 淡入替换
4. 用户切 1:1 → 请求 full；用母版占位并按 EXIF 尺寸**预布局**，消除 2x 跳变
5. 无缩略图 → 卡片式加载占位（图标脉冲 + 200ms 淡出）
```

### 7.3 调整与裁切烘焙（ADR 0007 + 2026-12-08 LR 裁切重建）

调整 tab 顶部为 **「裁切与拉直」** 区块（进入/完成 `R`、比例预设芯片 + 自定义 `W:H`、比例锁 `A`、横竖反转 `X`、`-45°..+45°` 角度滑杆 + 拉直尺工具 + 90° 旋转/水平垂直翻转、构图参考线循环、像素尺寸读数与独立「复制裁切 / 粘贴裁切」），下方接 **七条色调滑杆**：曝光 **±3.0 EV（步进 0.3）** / 对比度 / 饱和度 / 阴影 / 高光 / 色温 / 色调
（后六个各 ±100）。色调预设、`Ctrl+Shift+C/V`、「沿用前张」与「套用到选中 N 张」只传递 7 项色调，与裁切完全正交。
键盘微调「[」「]」= ±0.3 EV、Shift = ±0.9 EV，双击标签归零。

- 拖动只改内存（`AppState::set_adjust_field` → 量化 + 钳制），**350ms 去抖**后写回
  `folder_db.adjustments`；切图 / 换目录 / 退出（`Drop`）前强制 flush——flush 必须用
  「写入当时」的 `current_dir + folder_db`，否则相对路径会算到新目录上。
- 参数持久化在文件夹数据库的 `adjustments` 表（键为相对路径，分隔符统一为 `/`）。
- 预览重算在后台 executor：`ImageManager::render_adjusted_master` 取 2560 母版像素
  （内存缓存最近 2 张，拖动期间只重算色调 + 重编码，不重复解码原图）→ `apply_tone8`
  → JPEG → 回主线程写回 `preview_image`；**主线程零像素工作**。
  母版是 8-bit，RAW 与 JPEG 同口径；ADR 设想的 RAW half_size + 16-bit 母版尚未实现
  （大范围拉曝光会有条带，见 §13 遗留）。
- 渲染世代 `adjust_render_seq` 只认最新一次结果（快速拖动丢弃过期帧），切图后按
  `adjust_path` 丢弃；未调整母版加载晚于调整预览完成时不覆盖它。
- 参数全零 → 短路回未调整母版（ADR「零回归」）；有调整时 1:1 不切原图
  （原文件没有烘焙参数，否则调整效果静默消失）。全尺寸重算属遗留项。

### 7.5 视频与非图片格式（决定：不解码、不抽帧）

`mp4 / mov / m4v / avi` → `ImageFormat::Other`——只被扫描、归类、计数，**不进入图片管线**。

- **网格**：主题 `muted` 占位 + 胶片图标 + 「视频」；左上角徽标显示**真实扩展名**（`MP4`/`MOV`），不再统一显示 `OTHER`（与中央重复）。
- **预览**：不解码、不抽帧，只给一条出口——**「用默认软件打开」**（`open::that`，后台任务调用）。
  缩放 / 检测框 / 对焦点这些叠加语义对视频不成立，所以视频态工具条只保留「返回网格」。
- **明确不做**（2026-09 决定）：不打包 ffmpeg（实测发行版依赖闭包 **223 MB**，自制最小构建也要 10–20 MB），
  也不走"解析内嵌封面"的零体积路子——实测相机 MOV 无 `covr` atom，覆盖不到真实文件。
  收益（照片库中视频占比约 **0.1%**：1664 张照片 vs 2 个视频）不匹配这个体积成本。

### 7.4 直方图与剪切警告

- 直方图（`views/histogram.rs`，信息 Tab 与调整 Tab 共用）：`64px` 高内嵌槽（`theme.tab_bar` 底色 + `0.5px` 描边 + 四等分暗房微网格线），当前图实柱（`theme.primary`）叠加在原图幽灵柱基线上；左上 `暗 X.X%` / 右上 `亮 X.X%` 溢出角标均垫半透明表面胶囊背板（`inset_bg.opacity(0.86)` + `0.5px` 边框），保证峰值触顶时文字仍清晰可读；超阈值（`>= 0.1%`）分别以 `theme.info` / `sem.reject` 着色。
- 剪切警告（`O` 键）：与图同尺寸的 PNG 叠加，`opacity 70%`，红 = 高光溢出、蓝 = 死黑。
- 两者都有**内存缓存**（按完整路径），切图复用避免重复解码。

---

## 8. 异步与事件协议

### 8.1 通用长任务形态

所有长任务都是同一个模式，移植时**统一实现一次**，各处复用：

```
状态机：idle → running(progress: done/total/current) → done(summary) → idle
        running 期间可 cancel（置位取消令牌，worker 逐张检查后提前退出）
UI：细进度条 + n/m + 当前文件名 + ✕ 取消（Esc 同义）
完成：状态栏摘要，4s 自动消失
```

任务：扫描、识别、批量操作、导出、重复检测、技术质量评分。

### 8.2 事件表（后端 → 前端，共 14 个通道）

| 事件 | 负载 | 用途 |
|---|---|---|
| `scan:progress` | `{stage: scan\|exif\|thumb, done, total}` | 扫描三阶段进度 |
| `scan:done` | `{total, directory}` | 扫描结束（含启动自动恢复场景） |
| `capture:enriched` | `{indices[]}` | EXIF 批量回填完成（增量重排） |
| `thumb:ready` | `{path}` | 缩略图就绪 → 版本号递增刷新 |
| `recognize:progress` | `{done, total, currentPath}` | 识别逐张 |
| `recognize:done` | `{total, confirmed, needsReview, unrecognized, failed}` | 识别汇总 |
| `batch:progress` / `batch:done` | `{done,total,currentPath}` / `{success,failed}` | 批量文件操作 |
| `export:progress` / `export:done` | 同形态 | 批量导出（独立通道，避免与批量操作互相覆盖） |
| `duplicates:progress` / `duplicates:done` | `{done,total}` / `{groups: string[][], error?}` | 近重复检测 |
| `quality:progress` / `quality:done` | `{done,total,currentPath}` / `{total, scores:[path,score][]}` | 技术质量分 |

约定：事件接线集中在**一处初始化**（用一个哨兵位防重复订阅）；
异步回填一律带**序号守卫**（防止切图/切目录后旧请求串数据）。

### 8.3 两个必须实现的一致性机制

**① 扫描生成号（generation）**

每次扫描把生成号 +1；后台的 EXIF 提取与缩略图任务都带着自己的生成号，
回填前检查"我还是当前代吗"，不是就**丢弃结果**。没有这个，切目录时旧任务会把
**上一个目录的元数据写到新目录的列表里**。

**② 目录任务追踪（per-directory task tracker）**

批量识别 / 重复检测两类任务各持一个：
- 防并发（同类型任务运行中拒绝再启动）
- 切目录时**只取消该任务**，不复用旧令牌
- 旧 worker 完成后**不能**复位新任务的状态

### 8.4 两阶段破坏性操作

文件操作、导出都是**干跑预览 → 确认 → 执行**：

```
① 干跑（不碰文件）：返回条数 + 逐条清单（源路径 → 目标路径）+ 额外拉入的兄弟文件数
② 用户确认（显示前 20 条清单 + "其中 M 个来自同名同步"警告）
③ 执行：逐文件推进度；结果明细（成功/失败 + 失败原因可滚动列表）
④ 可撤销（移动/复制/重命名）：单槽撤销日志，Ctrl+Z 执行逆操作 + 全量重扫
```

**批量操作的对象边界**：`paths` 显式传入（= 当前筛选结果）；**空数组 = 空操作集**，
绝不回退成全量目录（防"筛选后误操作整个目录"）。

### 8.5 启动自愈

启动时后端会按上次目录自动恢复扫描（缓存命中约 200ms），
**扫描完成事件可能早于界面挂载**。因此前端初始化时必须主动：
读配置的 `lastDirectory` + 拉一次全量 captures 补齐状态。否则界面会显示空目录。

---

## 9. 区域细则

### 9.1 统一工作区顶栏（`40px`，`views/header.rs`）

整合原顶栏、左活动栏视图切换与独立来源栏为三段式单行壳体，底边 `0.5px` 发丝线（`theme::BORDER_WIDTH`），`1366×768` 零换行零溢出，零中点分隔符：

- **左组**：左栏切换图标按钮（`Ctrl+[`）| 返回 / 上一级 / 刷新（`F5`）+ 最多 3 段可点击 `/` 目录面包屑（悬停完整路径）+ 收藏星标 + 条件琥珀 `SD 只读` 芯片（`sem.removable_amber`，仅浏览可移动存储卡时显现）。
- **中组**：3 段视图切换器（`图库` / `预览` / `名录`，`0.5px` 描边 + `tab_bar` 轨道 + `tab_active` 滑块），与 `G` / `T` 走同一动作。
- **右组**：
  - `AI 识别` 主强调按钮（带未识别计数，如 `AI 识别 12`，`Ctrl+B` 同义；识别中/无剩余时切次级禁用）；
  - `导入` 次级按钮（`Ctrl+Shift+I`）；
  - `显示` 快捷 Popover（`viewing-control-popover`，`Anchor::TopRight`，纯实色 `popover` 底 + `0.5px` 边框 + `overlay_shadow()`，零 `backdrop-filter`）：内含明暗主题切换、4 套强调色预设、5 档画布背景、堆叠模式分段、含子目录开关、条件 SD 卡 `仅 JPEG / 含 RAW` 切换、预览标后自动前进开关与关灯模式三段速切（关闭 / 暗光 / 全黑）；
  - 独立光圈 `关灯` 图标按钮（`IconName::Aperture`，`L` 键三态循环：关闭 / 暗光柔亮 / 全黑实色强调）；
  - 右栏切换图标按钮（`Ctrl+]`）与 `设置` 图标按钮（`Ctrl+,`）。

### 9.2 已退场壳体（`activity_bar.rs` 与 `source_bar.rs`）

原 `40px` 左活动栏与 `34px` 独立来源栏已从工作区移除：面板显隐、目录面包屑、收藏、SD 只读标、主题与视图切换全部收口至 §9.1 的 `40px` 统一顶栏；可移动卡扫描模式（`仅 JPEG / 含 RAW`、`仅本层 / 含子目录`）与快捷保存/导入收口至 `filter_bar.rs` Row 2 动作栏与 `显示` Popover。

### 9.3 左栏（`views/left_panel.rs`，默认 `200px`，`200–480px`）

由 Dock 停靠区承载「文件树 / 批量操作」双 Tab，统一 `0.5px` 边框与 Obsidian Slate / Archival Herbarium 表面，**零左彩条**：

**文件树**
- 顶部操作按钮：`打开文件夹`（`Ctrl+O`）。
- **可移动存储卡单行卡片（`200px` 窄栏适配）**：在线绿点 + 存储卡图标 + `min_w_0 truncate` 卷名 + 紧凑剩余容量（如 `248G`）+ `flex_shrink_0` `导入` 按钮，严格单行绝不换行。
- **收藏 / 文件夹与子目录 / 最近打开**共用单行模板（`render_dir_row`，高 `26px`，激活行用 `selection` 底 + `0.5px` `primary.opacity(0.45)` 边框）：名称弹性截断 + 独立 `flex_shrink_0` 行尾操作槽（星标 / 最近移除 `×`），按钮绝不覆盖目录名且显式 `cx.stop_propagation()` 阻断冒泡误切目录。
- 底部固定入口：`查找近重复照片`。

**批量操作**：见 §10.4（保留无筛选安全门控与显式解锁逃生门）。

### 9.4 筛选栏与独立动作栏（`views/filter_bar.rs`，仅网格态）

严格拆分为**两行独立结构**，均有 `0.5px` 底部发丝线，避免动作按钮挤入筛选行：

1. **Row 1 筛选与排布栏（高 `36px`）**：
   - 左区：紧凑实时搜索框（`Ctrl+F` 聚焦，内嵌 `×` 调 `clear_search_query`，占位「搜索物种/文件」）+ 高频观鸟快捷筛选分段（`全部` / `入选` / `待复核 N` / `未识别`）+ `更多筛选` 展开开关；
   - 右区：`排序` 下拉 + 升降序按钮 + `堆叠模式` 速切芯片（`连拍堆叠` / `同名合并` / `不堆叠`）+ `每行列数` 下拉（2–5）。
2. **条件激活筛选摘要芯片条**（有筛选条件时显示）：全部中文化标签（如 `JPEG` / `RAW` / `ARW` / `视频`、`≥ 1星`..`≥ 5星`、`入选` / `淘汰` / `未标记`、五色标名+色片、`搜索: ...`、`物种/镜头/关键词: ...`，彻底消除 Rust `{:?}` 泄露与中点分隔符），逐枚带 `×` 独立移除 + 末尾 `清除全部`。
3. **可展开内联高级筛选面板**（紧贴 Row 1 下方，紧凑 2 行）：格式 / 评分（`1★–5★` `≥N`）/ 旗标 / 识别态 / 五枚去饱和色标方片 / 可搜索多选 Combobox（物种、镜头）/ `仅 0B 空文件` 开关。
4. **Row 2 独立左对齐动作栏（高 `34px`，位于筛选栏/展开面板正下方，适配 `1366×768` 中央 `898px`）**：
   - **本地目录**：`识别选中` / `AI 识别`、`连拍选优 (K)`、`入选 (P)`、`淘汰 (X)`、`导出`、`保存`、`近重复`、`重命名`、`重扫` 与 `已选 N`；
   - **可移动存储卡（SD/CF）**：隐藏不适用本地破坏动作，改为 `仅 JPEG / 含 RAW` + `仅本层 / 含子目录` 分段控制与 `导入…`。

### 9.5 网格（`views/grid.rs`）

**Zone A 校准中性画布 + 等高虚拟化（`uniform_list`）**：
- 画布底色走 `viewing_background_color` / `viewing_canvas_style`（严格零彩度或四档暗房灰），内边距 `12px`，行/列距 `12px`。
- 每张卡片严格等高：`5px` 顶部堆叠台阶槽 + 正方形 `thumb_edge` 图片槽 + `46px` 双行标本信息脚（第 1 行色标方点 + 物种中文名或文件名 + 识别状态；第 2 行等宽焦距/快门光学遥测 + 语义星级）。
- **等比缩略图防裁切**：通过 `fit_thumbnail(thumb_edge, (w, h))` 算出显式 `.w().h()` 居中渲染，竖构图与宽幅照零拉伸零裁切；淘汰态图片降至 `opacity: 0.48`；选中态 `2px` 强调环，零卡片投影，零左侧竖彩条。
- **堆叠与连拍显性化**（纯逻辑在 `model/stacks.rs`）：
  - 顶部 `3px` 居中台阶条（仅多成员堆叠格在固定 `5px` 槽内绘制）；
  - 左上中性语义角标：`JPG+ARW`（同画面多格式）或 `连拍 ×N`；
  - 右上语义旗标块（入选绿勾 / 淘汰红叉）；左下 `★ 最优` 徽标（连拍最优帧）；右下 `×N` 多主体徽标；
  - 选中堆叠卡片底缘绝对定位浮叠 `28px` **内嵌成员切换带**（点击成员芯片直切激活格式/连拍帧 + `Q/E` 提示，调用 `stop_propagation()` 不误触卡片，不改变行高）。
- 完整保留 `photo-grid-a11y`、`("grid-row", usize)` 与 `("grid-cell", usize)` 无障碍及冒烟 ID，右缘叠 `Scrollbar::vertical(&state.grid_scroll)`。

### 9.6 预览、1:1 导航缩略图、双图对比与胶片条（`views/preview.rs` / `filmstrip.rs` / `slideshow.rs`）

**纯净校准舞台**：
- Zone A 校准中性画布，内边距 `16px`；图源 `master`（超过母版或 1:1 切全分辨率原图，保留已就绪母版垫底 `preview-image-backdrop` 与在途加载胶囊 `preview-loading`）。
- **移除常驻 `Shift+拖拽` 教学条幅**：平时画布 100% 洁净；仅在开启「框选模式」、按住 `Shift`、拖拽画框或按住 `\` 对比原图时，于左上角显现精简状态胶囊。
- **滚轮与缩放**：纵向滚轮 = 以光标为锚点连续缩放（指数映射，无需按 Ctrl），横向分量 = 平移，左键拖拽 = 平移，双击切换 `适应 ⇄ 1:1`。

**四大光学叠加层**（坐标随缩放平移同步，无彩虹杂色）：

| 叠加 | 键 | 形态 |
|---|---|---|
| 语义检测框 | `V` | `theme::semantic_colors` 区分：选中主体 `2px` `bbox_selected` + 顶部标签胶囊；其余已确认 `verified`、待复核 `review`、未识别半透明白；保留小框优先命中点击直达右栏「校核」 |
| 相机 AF 对焦准星 | `F` | `af_reticle` 四角 L 形光学刻度角标 + 中空十字臂（中心留净空，绝不遮挡鸟眼瞳孔） |
| 剪切警告 | `O` | 同尺寸 PNG 叠加，70% 不透明（红 = 高光溢出，蓝 = 死黑） |
| 手动框选补漏 | `Shift`+拖拽 / HUD「框选」 | `review` 琥珀实框，松开即调 `Recognizer::recognize_region` 追加新主体入 `subjects`，拖拽中按 `Esc` 或右键取消 |

**1:1 审焦导航缩略图（`preview-minimap`，`136×96px`）**：
- 当 `effective_zoom > 1.05` 且图片溢出视口时浮现于画布右下角（纯几何判断在 `model/preview_math.rs`：`should_show_minimap` / `minimap_geometry` / `minimap_click_to_pan`）；
- 直接复用已解码 `preview_image`（零额外解码），叠加实时视口框，支持点击与拖拽瞬移平移，便于 1:1 检视鸟眼锐度。

**双图同步并排对比模式（`C` 键，`state.compare_mode`）**：
- 按 `C` 或点底部 HUD `对比 C` 开启（网格态自动切入预览）；若多选 ≥2 张则直接对比前两张，单选时自动配对可见序列下一张（无足够照片时给出清晰提示）；
- 校准双窗格分屏（中间 `0.5px` 竖线），副图按需经 `ImageManager` 懒加载 `compare_secondary_image`，双窗格同步缩放、平移与双击 `适应 ⇄ 1:1`；
- 顶部 `32px` 控制条提供 `适应` / `1:1` / `交换` / `退出对比 (C)`；每个窗格底部展示文件名、EXIF、体积、旗标与一键 **`保留此图`**（保留侧标 Pick、对侧标 Reject）。

**精简底部悬浮 HUD（`preview-bottom-hud`，最大宽 `<= 580px`，实测约 `472px`）**：
- `0.5px` 边框 + 高不透明 `popover` 底 + `floating_toolbar_shadow()`，**零 `backdrop-filter` 模糊**，自身吞掉指针与滚轮事件；
- 分组：`− / 倍率(适应⇄1:1) / + / 1:1或适应 / 主体 Z` | 条件内嵌堆叠成员切换（`JPG`/`ARW` 或帧序号）| 高对比叠加开关（`框 V`、`对焦 F`、`溢出 O`、`框选`、`校核 R`、`对比 C`）| `图库 G`。

**底部虚拟胶片条（`views/filmstrip.rs`，高 `80px`）**：
- `0.5px` 顶发丝线，Zone A `tile_well` 槽位，`2px` 强调色激活框，语义入选/淘汰角点与淘汰降淡，`R+J`/`×N` 堆叠标与 `已调` 徽标；
- 严格保持 `THUMB_W = 96`、`THUMB_GAP = 6`、`PAD = 8`、`filmstrip-list` 与 `("filmstrip-thumb", idx)`；普通纵向滚轮直接映射横向滚动，换图自动滚入可视区，滚动条独立置于缩略图下方。

**全屏幻灯片（`views/slideshow.rs`，`S` 键）**：
- Zone A 校准中性底 + `0.5px` 边框悬浮 HUD，物种中文名旁并列斜体拉丁学名与语义旗标微标，标记快捷键严格仅作用于当前放映帧。

### 9.7 右栏 RightPanel（信息 / 调整 / 校核 / 保存 四 tab）

右停靠区由 Dock 承载四个 2 字短名 Tab：**信息 / 调整 / 校核 / 保存**，默认激活「信息」（`active_index(0)`），宽度范围 `240–480px`、默认 `268px`（旧配置 `<240px` 平滑升至 `240px`）。

**统一容器与共享原语（`views/right_panel/components.rs`）**：
- **三段式壳 `rp_shell`**：由 `rp_shell` 统一提供可选 `sticky_top` + 贴右缘纵向滚区 `scroll_area_v`（4 个 `ScrollHandle` 统一由 `AppState` 持有）+ 可选 `sticky_footer`（`0.5px` 顶线 + `theme.sidebar` 底色）。
- **硬约定**：全 `0.5px` 边框（与全局 `theme::BORDER_WIDTH` 同源）、全色走 `cx.theme()` 与 `theme::semantic_colors(cx)`、最小 `12px` 字号、零中点分隔符、零投影、零左彩条。
- **富多选横幅（`rp-multi-select-banner`）**：`selected_indices.len() > 1` 时顶置显示，由 `summarize_selection` 计算并呈现已选张数、总体积（KB/MB/GB）与语义入选/淘汰/未标计数，在 `240–480px` 全宽均零溢出。

**① 信息 tab（`views/right_panel/info.rs`）**：无选图时显示 `rp_empty_state("未选择图片")`；多选顶置 `rp-multi-select-banner`。滚区按高频选片顺序排布：
1. **文件概览**：截断文件名 + 行尾中性等宽格式徽标 + 单行等宽分辨率与体积 + 0B 空文件告警 + `64px` 直方图（仅数据就绪时渲染，角标带半透明胶囊背板）。
2. **快速标记**（`1366×768` 首屏免滚触达）：五星评分（非零显示「清除」）、旗标分段（`入选 / 淘汰 / 无`）、6 枚色标方片（透明底清除格 + 5 枚去饱和摄影色标）。
3. **物种识别**：语义状态芯片 + 中文种名 + **斜体拉丁学名** + 等宽相似度/间隔 + 失败阶段与候选 + 多主体列表（点击直达校核）+ 3 枚等宽按钮（`重认` / `检测框` [`btn-toggle-bbox` 在亮/暗双主题均以强调轻底 + `0.5px` 强调描边 + 强调前景清晰标明开启态] / `校核`）。
4. **可编辑关键词**：已有关键词芯片带 `×` 独立移除 + 内联输入框（`state.keyword_input`，回车或 `+` 新增）+ 一键观鸟快捷标签（`飞版`、`呆版`、`觅食`、`水倒影`），经 `engine_ops::batch::set_keywords` 持久化到 `FolderDb::set_keywords`。
5. **拍摄参数**：2×2 `rp_inset_box` 曝光四格（等宽数值）+ 「详情/收起」展开机身、镜头、拍摄时间、GPS 与对焦点。

> **作用域**：右栏快速标记、关键词与调整均作用于**选中集**（多选批量），显示值取主选中项。

**② 调整 tab（`views/right_panel/adjustments.rs`）**：无选图走空态；多选顶置 `rp-multi-select-banner`。
- **头部与直方图**：仅非中性时显现「已调整」与「全部重置」；`64px` 实时直方图带角标背板胶囊，统一按当前路径取数防串图。
- **三组 7 条滑杆**：基础（曝光 `±3.0 EV` 步进 `0.3` / 对比度）、光影（高光 / 阴影）、色彩（饱和度 / 色温 / 色调）；双击标签归零。
- **复用、批量与预设**：单行 `复制 / 粘贴 / 沿用前张`（多选下接全宽「套用到选中 N 张」）；预设芯片（`adjust-preset-{i}`）激活态在亮/暗双主题均具高对比强调边与前景，标题右侧提供 `保存` 与条件 `删除`。

**③ 校核 tab（`views/right_panel/subject_review.rs`）**：
- **空态**：未选图显示 `未选择图片`；无主体显示 `暂无主体` + `识别当前图` 按钮及「或在预览画布按住 Shift 拖拽手动框选」提示。
- **自动聚焦待复核主体**：进入校核或切图且尚未选中有效主体时，自动定位到首个 `needs_review` 待复核主体（无待复核则回退主主体 `0`）。
- **单只校核与聚合墙**：`sticky_top` 固定导航条（`< #N pos/total >` + 语义状态芯片 + 焦点激活 `1-5` 提示）；`144px` Zone A 校准 `tile_well` 裁片框（按 `right_panel_width` 动态等比适配）；头部、Top-5 候选、名录检索与 2 列同种聚合墙统一斜体拉丁学名；切离「校核」Tab 或折叠右栏时由 `dock_panels::active_right_panel` 自动复位 `SubjectReview` 焦点。

**④ 保存 tab（`views/right_panel/copy.rs`）**：统一 `0.5px` 边框与 `semantic_colors(cx)`，`rp_shell` + `sticky_footer` 固定操作底栏，滚动主体含范围（`已选 N / 范围 N` + `同时复制配对 RAW`）、保存位置、等宽计划摘要与条件失败列表；底栏三态互斥（计划态主按钮 / 执行态进度与取消 / 完成态语义区分 `Check` 与 `TriangleAlert`）。

### 9.8 状态栏（`24px`，`views/status_bar.rs`）

`0.5px` 顶部发丝线，三段式，以 `0.5px` 竖向发丝线分隔，**零中点分隔符**，最低 `12px` 字号：

- **左段**：当前目录绝对路径（等宽截断，tooltip 看全路径）。
- **中段**：`共 N 项`（有筛选时 `显示 M / N 项`）| 条件 `已选 K 项` | 条件堆叠模式 / SD 跳过 RAW 标 | 条件可点击「待复核」直达芯片（`status-review-queue`，点击即筛出 `NeedsReviewSubject` 并定位）。
- **右段（互斥优先级）**：

```
扫描中 > 识别中 > 导出中 > 近重复检测中 > 缩略图生成中 > 4s 瞬态提示 > 识别地区 + 就绪
```

任务进行中展示细进度条（`64px` 宽）、等宽 `done/total`、截断当前文件名与 `×` 取消按钮；推理等同步长任务跑在后台线程，前台每 `250ms` 回写进度。

### 9.9 右键菜单（`views/context_menu.rs`，单一实例）

- 单一顶层实例，`0.5px` 边框、`radius_lg = 6px`、纯实色 `popover` 底 + `overlay_shadow()`（零 `backdrop-filter`），完整支持键盘 `↑`/`↓`/`Enter`/`Esc` 导航与多选动态作用域文案（如「识别选中的 3 张」「移至回收站（3 张）」）。
- 高度按内容自适应，超出视口时限高滚动；渲染后按实际宽高钳制到视口边界，不溢出屏幕。

### 9.10 居中模态弹窗家族（全量 `0.5px` 边框，禁用侧滑抽屉）

全部 8 个弹窗统一采用居中模态遮罩、`0.5px` `theme::BORDER_WIDTH`、Obsidian Slate / Archival Herbarium 表面、`radius_lg = 6px`、`overlay_shadow()`、最低 `12px` 字号与 `44px` 顶栏 / `48px` 底栏节奏：

| 弹窗 | 尺寸 | 关闭策略 | 结构要点 |
|---|---|---|---|
| **导入照片**（`import_dialog.rs`） | 全窗内嵌（四周留白 `16px`） | 四层 `Esc` / 顶栏 `×`（执行中仅停止不强关） | 顶栏模式分段（复制/移动/添加，`只读卡保护` + 行内 `只读卡不可移动`）+ 响应式左来源栏（`220/200px`）+ 中央校准审阅区（筛选栏 + 独立左对齐勾选/三态日期分桶行 + `fit_thumbnail` 网格 / 单张预览）+ 响应式右目标栏（`292/276px`，单行空间遥测 `余 X / 需 Y` + 顶置完成卡），见 §10.3 |
| **设置**（`settings.rs`） | `900×620` | 遮罩 / `Esc` / `×` | 左侧 `185px` 5 页分组导航（`通用设置` / `界面字体` / `识别与性能` / `快捷键指南` / `关于与诊断`）；通用设置含 4 套命名强调色预设卡（林苔/翠羽/暖岩/极简墨白）+ 自定义 hex、5 档画布背景、扫描/自动前进/记忆位置；快捷键指南含 `Ctrl+F` 与 `C`；**改动即保存** |
| **导出**（`export_dialog.rs`） | `580×580` | 遮罩 / `Esc` / `×` | 预设管理（新建/保存/删除）+ 长边 + JPEG 质量 + 命名模板（实时预览）+ 目标目录记忆 + 内嵌进度条 |
| **重复照片**（`duplicates_dialog.rs`） | `780×580` | 遮罩 / `Esc` / `×` | 汉明距离阈值分段（`6/8/10/12/16`，默认 `10`）+ 分组对比卡（首张语义「保留」标）+ 「其余标 Rejected」与「保留首张，其余移入回收站」 |
| **批量重命名**（`rename_dialog.rs`） | 宽 `560` | 遮罩 / `Esc` / `×` | 模板输入 + 起始序号 + 实时 Before/After 对照表，应用后入撤销栈 |
| **批量操作确认**（`batch_confirm.rs`） | 宽 `480` | 遮罩 / `Esc` / `×` | 展示干跑清单与同名同步提示，确认后执行 |
| **连拍选优确认**（`burst_confirm.rs`） | 宽 `460` | 遮罩 / `Esc` / `×` | 列明连拍组数与判定规则（文件体积降序 → 路径升序）+ 危险按钮标为淘汰 |
| **移至回收站确认**（`delete_confirm.rs`） | 宽 `440` | 遮罩 / `Esc` / `×` | 列明目标张数与明细，确认后移入回收站（支持 `Ctrl+Z` 恢复） |

### 9.11 鸟种名录与标本档案（Species Atlas，`views/stats.rs` + `model/atlas.rs`，`T` 键）

以自然史标本档案风格重塑全局物种统计页，读取 `GlobalDb::species_stats`、`GlobalDb::species_monthly_counts` 与 `GlobalDb::photos_of_species_with_date`（复用既有 `species_index.date_taken`，**零数据库迁移**），分类信息由 `model/atlas.rs` 结合 `data/taxon/taxonomy.json`、`zh_names.json` 与 `CatalogDb::lookup_latin_by_cn` 懒加载并进程内缓存：

- **顶部紧凑内联 KPI 与检索条（`0.5px` 底线）**：
  - 左区三组内联等宽 KPI（`0.5px` 竖向发丝分隔）：`记录鸟种` / `识别个体` / `覆盖目录`；
  - 右区：实时搜索框（`atlas_search_input`，匹配中文名 / 拉丁学名 / 科名，`Ctrl+F` 聚焦）+ 科属筛选芯片 + `导出 eBird CSV` 与 `返回图库` 按钮。
- **左栏物种索引（`320px`，视口 `< 1480px` 自动收窄至 `260px`，右缘 `0.5px` 线，保留 `stats_species_scroll`）**：
  - 顶部 3 段排序切换：`照片数` / `最近目击` / `按科分组`；
  - 按科分组态呈现**可折叠科分组头**（`atlas_collapsed_families`，中文科名 + 斜体拉丁科名 + 种数）；
  - 每条物种行呈现中文种名、**斜体拉丁双名法**、首末目击日期跨度、等宽照片数与占比细条（选中态 `selection` 底 + `0.5px` 边框，零左彩条）。
- **右栏标本档案区（保留 `stats_photos_scroll`）**：
  - **标本档案头**：`20px` 物种中文主标题 + 斜体拉丁学名 + 中性 `目 / 科 / 属` 分类芯片 + 观测遥测行（首见/末见日期与张数）+ 按文件夹观鸟点位快速筛选芯片；
  - **全年 12 个月观测节律柱阵**（`全年观测节律 1月–12月`）：基于 `GlobalDb::species_monthly_counts` 真实按月频次渲染，一眼辨别留鸟/冬候/夏候迁徙节律；
  - **Zone A 校准中性画布跨目录标本照片墙**：展示各目录对应照片与拍摄日期，点击通过 `open_stats_photo` 直达对应目录与选中照片。

### 9.12 覆盖层

- **地图浮层**：全屏；头部（标题 + `N 张有 GPS / M 张无 GPS` + 关闭）；地图瓦片 + 带 GPS 照片标记，点击可定位回网格；暗色主题下压暗瓦片保持照片高亮。
- **状态栏瞬态提示**：批量 / 导出 / 识别完成 / 撤销等摘要在状态栏右侧展示 4s 自动消失。

---

## 10. 关键流程

### 10.1 打开目录 / 启动恢复

```
启动 → 后端自动恢复上次目录扫描（缓存命中 ~200ms，事件可能早于界面挂载）
界面 → 初始化时主动读配置 lastDirectory + 拉全量 captures 补齐（自愈）
用户 → 顶栏刷新(F5) / 左栏「打开文件夹…」/ 收藏·最近卡片单击 / 空态"打开目录"
     → 同目录且已有数据则跳过；否则扫描 → 进度 → 完成 → 重拉全量
     → 失败必须复位"扫描中"哨兵并清空旧目录（否则旧数据 + 重试守卫死锁）
```

### 10.2 浏览与标记（culling 主循环）

```
网格 → 方向键/Q/E 定位 → 1-5 评分 / 6-9 色标 / P·X·U 旗标（可 Ctrl/Shift 多选批量）
     → 双击或 G 进预览（V 检测框 / F 对焦点 / O 剪切 / 滚轮缩放 / 拖拽平移）
     → S 幻灯片过片
     → 筛选栏收窄（旗标=入选 + 评分≥3）→ 进入批量操作
```

### 10.3 三栏暗房导入（`import_dialog.rs`，`0.5px` 统一规范与响应式双断点）

入口：顶栏「导入」/ `Ctrl+Shift+I`、左栏设备行「导入」按钮、或将文件夹/照片直接拖入主窗口（`ExternalPaths`）。保留原「打开文件夹…」及 `Ctrl+O`，直接浏览仍不需要导入。

- **顶栏（`44px`，`0.5px` 底线）**：左显示 `导入照片` 与 `只读卡保护` 徽标；中 3 段模式切换（`复制` / `移动` / `添加`），源为只读卡时禁用 `移动` 并在同行紧贴显示短原因 `只读卡不可移动`；右唯一 `×` 关闭（运行中仅触发安全停止）。
- **左侧来源（`220px`，`<1480px` 紧凑 `200px`，`0.5px` 右线）**：顶部「选择文件夹…」「刷新设备」与「包含子目录」；按「设备（含 DCIM / 只读 / 剩余空间） / 收藏 / 当前目录（截断路径 + 上一级 + 子目录） / 最近」四区分栏，零左彩条；打开导入默认不自动选中任何目录，需用户从左侧来源或「选择文件夹…」主动选源后再流式可取消扫描展示（每批 64 张首批即显；仅拖入或设备行「导入」等显式传源入口直扫）。
- **中央暗房审阅与筛选**：
  - **Row 1 筛选栏（`36px`）**：格式分段（全部 / JPEG / RAW / 视频）、仅已选、隐藏重复（带计数）、网格/单张分段、缩略图缩放密度（`2..=6` 列默认 `4`）。
  - **Row 2 独立左对齐操作与日期分桶栏（`32px`，严格位于 Row 1 下方）**：全选 / 反选 / 清空 + 三态拍摄日期分桶芯片（全选 / 部分选中 / 未选）。
  - **无框暗房网格**：同目录同 stem 自动折叠 RAW+JPG+XMP 画面组（`JPG+RAW+XMP` 与 `已导入` 清晰徽标），`fit_thumbnail` 显式 `.w().h()` 避 GPUI `img()` 陷阱，`viewing_canvas_style` 保证亮/暗主题高对比；固定高透明页脚防 `uniform_list` 破行；扫描完成后默认全部不勾选，让用户先手动挑图（可随时点全选或 `Ctrl+A`；外部拖入文件仅预勾拖入项）；支持双击进单张、`Shift+点击` / `Shift+方向键` 连选、`Ctrl+I` 反选、空格勾选。
  - **单张高清预览**：走落盘母版 `PathBuf` + 有界 `preview_cache(6)`；`on_prepaint` 实测舞台尺寸配合 `fit_in_rect` 精确布局；`Enter`/`G` 切换，底部独立控制条。
  - **四层 `Esc` 退出链**：输入框失焦回网格 → 取消移动确认 → 退出单张预览 → 安全停止运行中的导入或关闭弹窗。
- **右侧目标与规则（`292px`，`<1480px` 紧凑 `276px`，`0.5px` 左线）**：目标目录与最近目标（持久化于 `AppConfig.import`）、单行磁盘剩余空间遥测条（`余 X / 需 Y`，不足标红阻断）、5 种目录组织规则、扩展命名模板与实时完整目标路径预览、配对 RAW+XMP 联动、跨会话账本 L1/L2 分层去重（`config_dir/import_ledger.db`）、完成后自动打开目标、以及 150ms 去抖异步计划摘要。
- **执行与反馈**：`Running`/`Cancelling` 进度条带固定在 Footer 正上方（显示 `n/m`、字节、百分比、EMA `MB/s`、ETA、当前文件名与「停止」按钮）；`Finished` 顶部固定结构化汇总卡严格区分绿 `Check`（全成功）与琥珀 `TriangleAlert`（取消或有失败），仅存在失败时展开失败明细（支持「重试失败项」与「复制明细」）；最近一次成功批次接入 `Ctrl+Z` 撤销日志。
- **零写卡与缓存衔接**：导入预览与浏览可移动介质一律只读打开源库（`FolderDb::open_readonly_in_dir`）、缩略图写 `config_dir/import-thumbs`，绝不在存储卡源目录创建 `.pt/`；导入成功后将缩略图迁移至目标 `.pt/thumbs`，并在目标文件落地后再单事务迁移全部元数据。

实现：`photo-engine::{ingest, import_ledger, template, scanner, removable, exif}` + `photo-config::ImportConfig`；`state/import_session.rs` 持有独立状态机，`state/engine_ops/import.rs` 调同步引擎；`views/dialogs/import_dialog.rs` 渲染三栏暗房工作区。

验证入口：`xvfb-run -a cargo run -p photo-ui --example import_smoke`（覆盖 Light/Dark、1200×820 & 1366×768、RAW+JPG+XMP、日期子目录、四层 Esc 与单张预览 bounds）。

### 10.4 批量文件操作（筛选驱动，两阶段）

```
前提：必须有激活筛选（否则三按钮禁用 + 黄色警告条）
① 操作类型：移动 / 复制 / 删除（移动·复制需选目标目录，拒绝"目标 = 源目录"并提示）
② "同步同名文件"开关（默认关）→ 格式多选 chips（默认全选目录内出现的格式）
③ "开始执行" = 干跑预览（只算不动文件）
④ "确认执行（N 个）"：
   删除 → 红色确认框（前 20 条清单 + "其中 M 个来自同名同步"警告）→ 确认
   移动/复制 → 直接执行
⑤ 进度弹窗 → 结果明细（成功/失败 + 失败原因）
⑥ 撤销：Ctrl+Z（执行逆操作 + 全量重扫），结果显示在状态栏
同一面板还有：批量重命名（模板 + 起始序号 + 实时预览）与"导出…"
```

### 10.5 识别

```
B（所选）/ Ctrl+B（全部未识别，顶栏「AI 识别」按钮同义）/ Ctrl+Shift+B（重新识别全部）
→ 状态栏进度（n/m + 当前文件名 + ×/Esc 取消）→ 完成摘要 4s
→ 网格状态 / 右栏物种识别与校核台；单图失败细分阶段（检测/分类/名录映射/源图不可用）
```

### 10.6 其他

- **导出**：预设 / 长边 / 质量 / 模板（实时预览）/ 目标目录 → 进度 → 状态栏提示。
- **重复检测**：左栏底部「查找近重复照片…」或动作栏「近重复」→ 阈值档位 → 检测（后台 dHash + 汉明距离贪心聚类，
  200ms 进度 + 取消；作用域 = 当前目录全部照片，**同 stem 多格式组（RAW+JPEG）视为同一张不参与**）→
  分组卡片（首张 = 保留锚点，带语义「保留」徽标）→ 两个动作：**「其余标 Rejected」**（非破坏性，走旗标链路，
  网格/筛选即时生效）与 **「保留首张，其余移入回收站」**（二次确认；走 `delete_paths`）。
  结果与阈值落 `folder_db`（`.pt/data.db` 的 `duplicates` 表），重开弹窗直接读回，不重算。
- **鸟种名录（Species Atlas）**：`T` 或顶栏 `名录` 段 → 顶部内联 KPI + 搜索/科属筛选 + eBird CSV 导出；左栏 `照片数 / 最近目击 / 按科分组`（可折叠科头）+ 斜体拉丁双名法与目击跨度；右栏标本档案头 + `GlobalDb::species_monthly_counts` 真实 12 个月观测节律柱阵 + Zone A 跨目录标本照片墙，单击直达目录与照片（详见 §9.11）。
- **地图**：`M` → 全屏；弹窗"定位到网格" → 关地图 + 回网格 + 选中。

---

## 11. 平台能力映射（移植时必须逐项找替代）

| 能力 | 当前实现 | 移植要点 |
|---|---|---|
| 系统目录选择 | 平台对话框插件 | 用目标框架的原生文件对话框；不要把路径输入框当替代 |
| 打开外部链接 | 平台 opener | 桌面框架的 `window.open` 等价物常被静默忽略，必须走专用 API |
| 打开配置文件 / 日志 | 系统默认程序 / 文件管理器定位 | Linux `xdg-open` + 文件管理器 D-Bus 接口 |
| 剪贴板 | 写文本 / 写图片 | 图片写剪贴板需要平台图像格式转换 |
| 单实例 + 外部入口 | 未实现（原 Tauri 版：命令行参数 + 已运行实例事件转发；随导入功能一并移除，见 §10.3） | 桌面动作（KDE Solid / Windows AutoPlay）唤起时把窗口拉到前台 |
| 无边框窗口控制 | 平台窗口 API（拖拽/最大化/缩放热区） | GPUI 用 `TitleBar::window_options()`；Qt 用 `Qt::FramelessWindowHint` + 手写命中测试 |
| 自定义图片协议 | 应用自定义 scheme（三档流式 serve） | GPUI/Qt 直接把文件路径交给图像解码器更简单，但要自己做三档缓存与解码线程池 |
| 窗口权限 | 显式能力清单 | 沙箱化框架需声明；非沙箱框架可跳过 |

---

## 12. GPUI（`gpui-kit 0.12.0`）落地映射

> 面向 `gpui-kit = 0.12.0`（`use gpui_kit::*` 即 GPUI，`gpui_kit::component` = gpui-component，`gpui_kit::assets::IconName` = 完整 Lucide 图标集）。

### 12.1 crate 布局

```
photo-ui/            (唯一桌面前端 crate)
  src/
    app.rs           根视图（三栏 Dock 骨架 + 94 条 KeyBinding + 动作分发）
    actions.rs       Action 定义（PhotoBrowser / SubjectReview / ImportGrid）
    state/           AppState / engine_ops / review_ops / import_session / folder_picker / clipboard_file
    model/           §4 纯函数（a11y / adjust / atlas / best_frame / burst / context_menu / culling /
                     duplicates / ebird / export / filmstrip / filter / histogram / preview_math /
                     recognizer / region / sort / stacks / subject_review，独立 #[test]）
    views/           dock_panels / header / left_panel / filter_bar / grid / preview / filmstrip /
                     slideshow / stats / histogram / status_bar / title_bar / context_menu / scroll_area /
                     right_panel/ (components / info / adjustments / subject_review / copy) /
                     dialogs/ (import_dialog / settings / export_dialog / duplicates_dialog /
                               rename_dialog / burst_confirm / batch_confirm / delete_confirm)
    image/           三档图源（thumb / master / full）+ 解码线程池 + LRU 缓存
    theme/           material.rs（HCT/CAM16）+ scheme.rs（4 套预设 + 自定义 seed）
                     + mod.rs（双区色彩映射、BORDER_WIDTH、semantic_colors、viewing_canvas_style_for、LightsOutMode 暗房遮罩）
```

保留 `photo-domain` / `photo-engine` / `photo-recognize` / `photo-config` 四个 crate 全同步、无 UI 依赖，直接函数调用（§12.3）。

### 12.2 组件映射

> **图标资源（别踩的坑）**：gpui-kit 有两个 `IconName` 和两个资产包，别混用。
> - `gpui_kit::component::IconName`：**兼容用的精选枚举**，只有 101 个（`default-icons.txt`）。
> - `gpui_kit::assets::IconName`：**完整共享目录 1,830 个**，`IconName::ALL` 可枚举（含 `Aperture`、`Sparkles`、`Palette` 等）。
> - `gpui_kit::assets::Assets`：默认资产包，只嵌入那 101 个；本项目在 `main.rs` 与所有冒烟中统一使用 `AllAssets` 嵌入全量图标。

| 本项目 | gpui-component |
|---|---|
| 标题栏 | 默认请求系统装饰（`WindowDecorations::Server`）；仅客户端装饰时自绘 `34px` `TitleBar`（`0.5px` 底线） |
| 统一顶栏与显示控制 | `header.rs`（`40px`，`0.5px` 底线）+ `Popover`（`viewing-control-popover`，`Anchor::TopRight`，零模糊实色） |
| 左右边栏停靠 | **gpui-kit Dock**（`DockArea` + `DockSkin`）：左/右停靠区 + 中央面板，边缘拖宽 / 折叠显隐 / 宽度写配置 |
| 筛选栏下拉 / 多选 | `Select` / `Combobox`（镜头与鸟种可搜索多选） |
| 筛选摘要芯片 / 关键词芯片 | 统一 `0.5px` 边框圆角芯片 + 可编辑 `Input` |
| 滑杆（调整 tab、导出质量） | `Slider` |
| 开关（扫描含子目录等） | `Switch` |
| 网格 / 胶片条 | `uniform_list` / `h_virtual_list`（严格等高与显式 `fit_thumbnail` 尺寸） |
| 右栏四面板与共享原语 | `views/right_panel/components.rs`（`rp_shell` 三段式壳 + `0.5px` 无框分区 / `rp_segmented` / `rp_kv_row` / `rp_inset_box` / `rp_list_row` / `rp_empty_state` / `rp_multi_select_banner`） |
| 状态栏 | `status_bar.rs`（`24px`，`0.5px` 顶线，三段式 + 竖向发丝分隔） |
| 右键菜单 | `views/context_menu.rs`（顶层单实例、`0.5px` 边框、键盘导航、自动视口钳制） |
| 居中模态弹窗 | `views/dialogs/*`（全量居中模态 + `0.5px` 边框 + `overlay_shadow()`，禁用侧滑抽屉） |
| 主题与画布色板 | `theme/{mod.rs, scheme.rs, material.rs}`（双区色彩架构 + `semantic_colors(cx)` + `viewing_canvas_style`） |
| 直方图 / 观测节律 | `views/histogram.rs`（64px 柱状图 + 溢出胶囊背板）/ `views/stats.rs`（12 个月 Flexbox 柱阵） |

### 12.3 后端接入（无 IPC）

Tauri 层做的事，在 GPUI 里各有对应：

| Tauri | GPUI 等价 |
|---|---|
| `#[tauri::command]` + specta 绑定 | 直接调用 `photo_engine::*`（全同步） |
| `spawn_blocking` 包裹 | `cx.background_spawn(async move { ... })` 或 `cx.background_executor()` |
| `app.emit("scan:progress", …)` | `cx.update(...)` / `weak_entity.update(cx, …)` 回主线程改状态 |
| `Mutex<AppState>` | `Entity<AppState>`（GPUI 内部已是单线程模型，用实体而非锁） |
| `ptimg://` 三档协议 | 后台解码 → `Image::from_bytes(...)` → `img(...)`；缓存自己管（§12.5） |
| 事件监听 + 哨兵位 | 订阅实体变更（`cx.observe` / `cx.subscribe`），任务状态用 `Task` 句柄持有 |

**注意**：引擎是同步阻塞的，**绝不能**在渲染/主线程里直接调用扫描或识别；
一律丢到后台执行器，完成后回主线程更新实体。

### 12.4 键位与焦点

- 用 GPUI 的 Action + KeyBinding 体系：为 §5.6 的每个动作定义 `Action`（`actions!` 宏或带参数的结构体，
  如 `Rate(u8)`、`SetColorLabel(ColorLabel)`），在 `keymap` 里绑定键位。
- **焦点上下文**：给网格/预览/输入框设不同 `key_context`，把全局键位绑在窗口级 context 上；
  输入框获得焦点时切到文本 context，全局动作自然不触发（对应 §5.5 规则 1）。
- `Esc` 优先级链（§5.4）用一个中心化函数实现，键位只负责把 `Esc` 路由到它。
- `Ctrl+Shift+B` 三态用带参 Action 或三个独立 Action，别用"先看修饰键再分派"的运行时判断。

### 12.5 图片管线（GPUI 特有注意）

- `Image::from_bytes(ImageFormat, Vec<u8>)` 接受内存字节，**解码在后台做**，
  主线程只拿到已解码的图像句柄。三档缓存（thumb / master / full）自己实现，
  键用 `(路径, 文件大小, 档位)`。
- 缩略图网格：`uniform_list` 按**行**渲染（每行 `COLS` 个 cell），
  行高固定 = §4.8 的 `rowH`，可见行由 GPUI 自己裁剪，无需手写滚动计算。
- 预览的缩放/平移用 §4.6 的公式算出显示矩形，直接作用到 `img()` 的尺寸与偏移。
- 叠加层（检测框 / 眼框臂条 / 对焦点）用绝对定位的 `div()` 叠在图片上，
  坐标乘同一个缩放系数即可。

### 12.6 主题

- 主题由 `theme/scheme.rs` + `theme/mod.rs` 构建亮/暗两套 `ThemeConfig` 并赋给 `Theme::global_mut(cx).light_theme / .dark_theme` 后调用 `Theme::change(mode, window, cx)`；
- **Zone B 壳体表面**锚定 Obsidian Slate Dark（`#151716`–`#202423`）与 Archival Herbarium Light（`#F2F1EC`–`#FFFFFF`），不随 seed 变浊；未显式填全的字段会回落 gpui-component 默认值，因此映射表须保持完整；
- **Zone A 校准画布**严格 `chroma = 0`（`viewing_canvas_style` / `viewing_background_color` / `viewing_background_rgba`）；
- **Accent 强调色**：优先命中 3 套手工精调自然生态预设（林苔 `#4e7a5b` 默认 / 翠羽 `#2e7d8b` / 暖岩 `#b87d3b`），`极简墨白 #111111` 走单色退化，自定义 `#RRGGBB` 走 `material.rs` HCT 色调板；
- **领域语义色与边框**：统一由 `theme::semantic_colors(cx)`（`SemanticColors`）与 `theme::BORDER_WIDTH`（`px(0.5)`）提供，**不允许在视图代码里硬编码彩虹色或 `border_1()`**。

### 12.7 落地顺序建议

1. `photo-ui` crate 起来 + `Root` + 标题栏 + 三栏 Dock 空壳 + 双区主题切换（能看见框架）。
2. `model/` 移植 §4 全部纯函数 + 单测（**零 UI 依赖，可先做完**）。
3. 扫描 → `uniform_list` 网格 → 缩略图三档管线（第一张照片出现在屏幕上）。
4. 选择 / 标记 / 键位 / 视图切换（culling 主循环可用）。
5. 右栏信息与调整、筛选栏、状态栏、右键菜单。
6. 批量操作 / 识别 / 导出 / 统计 / 地图 / 幻灯片。
7. 主题 seed、动效、无障碍、打包。

---

### 12.8 日志（tracing 统一管道）

- **安装点**：`photo-ui` 的 `main()` 第一行 `logging::init()`，返回的 `WorkerGuard` 必须由 `main`
  持有到进程退出（否则非阻塞 writer 的缓冲日志会丢）。规格与 Tauri 版一致：滚动日切
  `<配置目录>/logs/ftpt.YYYY-MM-DD.log`（即 `~/.config/pt/logs/`），保留 14 份，stderr 同步输出，
  `tracing_log::LogTracer` 桥接第三方 `log::*`。
- **级别**：debug 构建默认 `debug`、release 默认 `info`，`PHOTO_LOG_LEVEL` 覆盖。
- **必须压制第三方 DEBUG 噪声**：GPUI 直接跑在 wgpu 上，`wgpu_hal` / `naga` / `cosmic_text` 在 DEBUG 级是刷屏级的——
  实测 14 秒 **88,348 行 / 5.6 MB**，加目标压制后 **67 行 / 3.6 KB**。Tauri 版没这个问题（WebView 挡在外面），
  把它的过滤器原样搬过来会踩坑。要查渲染问题时按目标显式打开：`PHOTO_LOG_LEVEL=debug,wgpu_hal=debug`。
- 设置「关于」页展示日志目录，并提供「打开日志目录 / 打开今日日志」两个入口。
- 启动第一行日志固定输出「版本 · 日志目录 · 数据根」——排查问题的第一个锚点。

## 13. 已知缺口与维护约定

### 设计层缺口（移植时可选修复）

1. 批量操作与重命名的对象边界依赖"必须存在激活筛选"，但用户无筛选时只能先造一个条件
   （缺"显式确认全量"的逃生门）。
2. 删除到回收站**无确认、无撤销**（`Ctrl+Z` 只覆盖移动/复制/重命名）——与批量删除的二次确认不一致。
3. 左栏两个多选下拉（镜头/鸟种）**无方向键导航**。
4. 右键菜单无键盘导航与最大高度滚动；网格无表格语义（虚拟列表未做行列语义）。
5. ~~框选识别只画框，尚未接识别动作。~~ **已于 2026-09-22 接线**：预览工具条「框选」toggle
   （scan 图标）→ 拖拽画框 → 松开即识别（跳过检测直接分类），结果作为新主体**追加**进该照片
   已有 subjects（漏检补充），落 folder_db + 全局索引（冒烟 `region_smoke`）。

### 实现层缺口

6. 面板宽度双轨（本地存储 vs 配置字段），不会跨设备同步。
7. ~~导出/导入目标目录互不记忆。~~ 导出目标目录已于 2026-09-22 记忆；旧导入于 2026-09-25 移除；2026-10-15 恢复的三栏导入复用 `copy_dir` 记忆目标。
8. ✅ 重复检测的阈值与结果都不落盘，重启后需重算。（2026-09-22 关闭：结果与阈值落 `folder_db`
   的 `duplicates` 表，重开弹窗读回；`duplicates_smoke` 覆盖「重开读回」）

### 维护约定（改这份手册的规则）

- 新增键位：更新 §5.6 表 + 快捷键页分组说明，并确保鼠标路径调用同一动作。
- 新增视图/面板：先扩 §3.3 的视图枚举与条件链，再明确它在 §5.4 `Esc` 链中的位置。
- 新增视觉变量：先判断它属于中性面、accent 一族还是领域情景色，进 §6 对应表；
  只有领域情景色可以进 `theme::mod` 的常量，**不允许在视图代码里写裸色值**。
- 新增批量/长任务：套用 §8.1 的状态机与 §8.2 的事件通道，并补生成号/取消令牌。

---

## 附录 A：后端能力清单（53 个 command，按域分组）

移植时按此清单对齐功能，逐个找 GPUI 侧的直接函数调用。

| 域 | 命令 |
|---|---|
| 目录与扫描 | `pick_directory` `scan_directory` `get_captures` `list_subdirs` `list_favorites` `add_favorite` `remove_favorite` `list_recent` `remove_recent` |
| 标记 | `set_rating` `set_flag` `set_color_label` `set_keywords` |
| 文件操作 | `delete_captures` `batch_op_preview` `batch_op_execute` `undo_batch_operation` `batch_rename` `export_captures` `export_adjusted` |
| 识别 | `recognize_captures` `cancel_recognition` `get_recognition` |
| 图像数据 | `get_histogram` `get_clipping_mask` `get_adjustments` `set_adjustments` |
| 配置与系统 | `get_app_config` `set_app_config` `open_config_file` `list_system_fonts` `copy_image_to_clipboard` `copy_text_to_clipboard` `log` `get_log_file_path` `open_log_file` `open_log_directory` |
| 统计（全局索引） | `get_species_stats` `get_species_photos` `export_bird_records` |
| 重复检测 | `find_duplicates` |

## 附录 B：纯函数自检清单（移植后必须有的最小测试）

每条都应是**独立可跑的断言**，不依赖 UI：

```
filterCaptures:
  · 设了日期区间 + dateTaken=null          → 排除
  · dateTaken 有值但解析失败                → 保留
  · formatFilter = RAW 通配                → 匹配 NEF，不匹配 JPEG
  · minRating = Three                      → None/1/2 星排除
  · recognitionFilter = NotRecognized      → 只留 recognitionStatus == null
hasActiveFilters: 全默认 → false；任一字段非默认 → true

compareCaptures:
  · 稳定性：同键保持原序

groupStacks:
  · 跨目录同 stem → 分两组
  · 同 stem 被打散 → 聚合到最早位置
groupByTime:
  · 相邻差 = 2000ms → 同组；2001ms → 不同组
  · 无时间成员 → 独立组且切断组链
pickPrimary: 组内有 jpg + nef → 选 jpg；纯 RAW → 组内首个

computeBurstGroups:
  · size < 2 不登记
  · 时间字段越界（13 月）→ 视为 null
pickBestFrame: 文件大小并列 → 路径字典序决定，且重复调用结果一致

clampPanAxis: disp <= container → 0
fitScale: 小图 → 1.0（不放大）
panAfterCursorZoom: 缩放后光标下的图像点坐标不变（浮点容差内）
renderNameTemplate: 未知占位符原样保留；非法字符被清洗；空结果回退原名

网格布局: 末行不满 COLS 时 cell 数正确、spacer 高度正确
```

---

## 附：快速核对（当前 GPUI 实现）

```bash
cargo test -p photo-ui       # model 纯逻辑（筛选/排序/堆叠/连拍/预览数学）+ 主题色彩单测
cargo run -p photo-ui        # 真机逐项目检（网格/预览/幻灯片/统计/弹窗/快捷键）
XDG_CONFIG_HOME=/tmp/ptlease-config xvfb-run -a cargo run -p photo-ui --example lease_smoke  # 无头冒烟
```

目检重点：窗口拖拽与八向缩放、`Esc` 优先级链、`markPaths` 在幻灯片下的作用域、
堆叠成员带与 `Q/E`、扫描切目录后旧任务不串数据、批量操作的干跑-确认-撤销闭环。
