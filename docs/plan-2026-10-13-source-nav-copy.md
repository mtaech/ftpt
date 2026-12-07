# 方案 C 落地计划：来源导航 + 保存到电脑

> 2026-10-13 · 依据 docs/prototypes/open-import.prototype.html 选定的 C 方案（双端复制台）。
> 本文件是开发任务分解与验收口径；实现由 cg 分组 DeepSeek 承担，Lead 只做接口冻结、监工与验收。

## 1. 目标

把「打开照片」和「把卡里的照片保存到电脑」分成两件清楚的事：

1. **打开就能看**——无需建库，`打开…` 支持文件夹（第一版；零散多选文件见 §6 排除项），打开后可直接浏览、筛选、标记。
2. **保存另做一件事**——右栏常驻「保存到电脑」面板，负责复制范围、配对 RAW、目标目录、冲突策略、进度与失败重试。

C 方案的三个可见结构：左栏**来源导航**、中部**来源栏**、右栏**保存面板**。

## 2. 已定假设（Lead 拍板，可被用户否决）

| 项 | 决定 | 理由 |
|---|---|---|
| 右栏面板 | 新增 Dock 面板（panel_name `PhotoCopy`，标签「保存」），**不替换**信息 / 调整 | Dock 按名字持久化布局，新增面板不破坏现有工作区 |
| 复制行为 | 第一版就**真实复制**（不是模拟） | 引擎层是这次的核心价值；UI 给计划摘要与逐文件校验兜底 |
| 源文件 | **不删除、不移动**；不提供「复制后清卡」 | 删卡不可逆，需单独设计 |
| 冲突 | 内容校验相同 → 跳过；同名不同内容 → 自动 `_1` 后缀 | 绝不静默覆盖 |
| 卡上 RAW | 浏览默认只显示 JPEG（沿用 `skip_raw_on_removable`）；复制时**独立**选择是否带配对 RAW | 浏览偏好不该决定复制范围，这是本次要修的核心问题 |
| 目标目录 | 新增配置 `copy_dir` 记忆上次目标（与 `export_dir` 分开） | 复制与导出语义不同，混用会让两边都不可预测 |
| 目录组织 | 第一版只做「保留原目录结构」；「按拍摄日期」列为后续 | 控制首版范围 |
| 左栏 | `文件树` 面板重构成来源导航（设备 / 收藏 / 文件夹 / 最近） | 原型 C 的左侧结构 |
| 离线设备 | 保留行、置灰、点击解释原因；不自动从收藏移除 | 拔卡不应该丢导航记忆 |

## 3. 任务分解

依赖：`T3 ← T1,T2`；`T4..T7 ← T3`；`T8 ← T4..T7`。
**同一时间只允许一个成员跑 cargo**（`flock /tmp/pt-cargo.lock …`），构建慢且互相阻塞。

| ID | 任务 | 写作用域 | 依赖 | 验收 |
|---|---|---|---|---|
| T1 | 引擎复制模块 | `crates/photo-engine/src/copy.rs`（新建）、`crates/photo-engine/src/lib.rs` | — | `flock /tmp/pt-cargo.lock cargo test -p photo-engine copy` 全绿；新增 ≥8 条单测 |
| T2 | 配置记忆复制目标 | `crates/photo-config/src/lib.rs` | — | `flock /tmp/pt-cargo.lock cargo test -p photo-config` 全绿；含缺键回退 + 往返 |
| T3 | 状态层与引擎桥 | `crates/photo-ui/src/state/app_state.rs`、`state/engine_ops.rs`、`state/mod.rs` | T1,T2 | `flock /tmp/pt-cargo.lock cargo check -p photo-ui` 0 warning；字段与函数签名按 §4 冻结 |
| T4 | 左栏来源导航 | `crates/photo-ui/src/views/left_panel.rs` | T3 | 对齐原型 C 左侧；`folder_picker_smoke` 仍过 |
| T5 | 中部来源栏 | `crates/photo-ui/src/views/source_bar.rs`（新建）、`views/mod.rs`、`views/grid.rs` | T3 | 面包屑 / 返回 / 上一级 / 范围切换 / RAW 开关 / 复制入口可用 |
| T6 | 右栏保存面板 | `crates/photo-ui/src/views/copy_panel.rs`（新建）、`views/dock_panels.rs` | T3 | 范围、配对 RAW、目标目录、冲突说明、进度、取消、完成态齐全 |
| T7 | 空态与入口接线 | `crates/photo-ui/src/app.rs`、`crates/photo-ui/src/actions.rs` | T3 | `打开…` 对话框（设备 / 本机文件夹）、空态、快捷键 |
| T8 | 冒烟与回归 | `crates/photo-ui/examples/source_nav_smoke.rs`（新建） | T4..T7 | 新冒烟全过 + `cargo test -p photo-ui` 不回归 |

## 4. 冻结接口（T3 按此落地，改动先通知 Lead）

```rust
// photo-engine/src/copy.rs
pub enum CopyItemKind { Primary, RawPair }
pub struct CopyItem { pub source: PathBuf, pub relative: PathBuf, pub kind: CopyItemKind, pub size: u64 }
pub struct CopyOptions { pub dest_root: PathBuf, pub pair_raw: bool }
// T1 实施补充：execute 需要目标根目录，故 CopyPlan 增加 dest_root（函数签名未变）
pub struct CopyPlan { pub items: Vec<CopyItem>, pub dest_root: PathBuf, pub total_bytes: u64, pub conflicts: usize, pub skipped_same: usize }
// conflicts = 目标同名但内容不同、将改名（stem_1.ext）的数量
// skipped_same = 目标同名且内容相同、将跳过的数量（与 conflicts 互斥；同名总数 = 两者之和）
// plan 阶段按文件大小快速判断，execute 阶段逐字节复核
pub struct CopyProgress { pub done: usize, pub total: usize, pub bytes_done: u64, pub current: String }
pub struct CopyReport { pub copied: Vec<PathBuf>, pub skipped: Vec<PathBuf>, pub failed: Vec<(PathBuf, String)>, pub cancelled: bool }

pub fn build_copy_plan(entries: &[(PathBuf, Option<i64>)], root: &Path, options: &CopyOptions) -> Result<CopyPlan, CopyError>;
pub fn execute_copy_plan<F: FnMut(&CopyProgress)>(plan: &CopyPlan, cancel: &AtomicBool, progress: F) -> CopyReport;
```

```rust
// photo-config：AppConfig 新增 pub copy_dir: Option<String>
// photo-ui/src/state/app_state.rs 新增
pub struct CopyDraft { pub scope: CopyScope, pub pair_raw: bool, pub dest_dir: Option<PathBuf>, pub preview: Option<(usize, u64)> }
pub enum CopyScope { Selected, VisibleRange }
pub copy: CopyDraft,
pub is_copying: bool,
pub copy_done: u32,
pub copy_total: u32,
pub copy_current: String,
pub copy_cancel: Arc<AtomicBool>,
pub copy_results: Vec<(String, Result<String, String>)>,
pub removable_drives: Vec<photo_engine::removable::DriveInfo>,
```

```rust
// photo-ui/src/state/engine_ops.rs 新增
pub fn start_copy(state_entity: Entity<AppState>, cx: &mut App);
pub fn cancel_copy(state_entity: Entity<AppState>, cx: &mut App);
pub fn refresh_removable_drives(state_entity: Entity<AppState>, cx: &mut App);
pub fn open_removable_source(state_entity: Entity<AppState>, drive: PathBuf, cx: &mut App);
```

## 5. 交付顺序

1. T1 + T2 并行（写作用域不重叠）。
2. T3 串行冻结接口。
3. T4 / T5 / T6 / T7 并行（按文件隔离），T5 独占 `views/mod.rs`。
4. T8 由 Lead 指定成员执行，产出冒烟证据。

## 6. 明确不做（首版范围外）

- 完整照片库、多工作区、项目 / 导入向导
- 复制后自动删除源文件、清卡
- 按拍摄日期归档、重命名模板
- 打开时多选零散文件（原型里「选择本机照片」仅为占位；先做文件夹 + 设备）
- 真实可移动设备验证（本环境无读卡器，沿用 `removable::set_removable_override` 覆盖）

## 7. 交付状态（2026-10-13 完成，Lead 验收）

| 任务 | 状态 | 验收证据（均为 Lead 独立复跑） |
|---|---|---|
| T1 引擎复制模块 | 完成 | `cargo test -p photo-engine copy` → 46 passed（含 copy::tests 18 条） |
| T2 配置 copy_dir | 完成 | `cargo test -p photo-config` → 29 passed |
| T3 状态层与引擎桥 | 完成 | `cargo check/test -p photo-ui` → 141 passed；预览刷新不在渲染路径 |
| T4/T5 左栏来源导航 + 来源栏 + 空态 | 完成 | 145 passed；folder_picker 16 / rescan 22 全过；截图目检 |
| T6/T7 保存面板 + 动作接线 | 完成 | batch_ops 25 全过；截图确认来源栏在筛选栏之上、徽标不再裁切 |
| T8 真实计数 + 端到端复制冒烟 | 完成 | `copy_smoke` 35 条 OK + ALL PASS |

回归网（Lead 全量复跑，全部通过）：photo-domain 39 / photo-config 29 / photo-engine 246(+1 ignore) / photo-ui 145；
冒烟：copy_smoke 35、folder_picker_smoke 16、rescan_smoke 22、grid_scroll_smoke 4、stats_smoke 16、
a11y_smoke 21、context_menu_smoke 31、batch_ops_smoke 25、lease_smoke 9。

### 已知限制（未验证 / 未做，不许当成已完成）

- **真实可移动设备未验**：本环境无读卡器，卡上判据仍靠 `removable::set_removable_override` 覆盖钩子；
  卡上 RAW 开关与「卡上保护模式」提示只在覆盖态下走过。
- **Dock 激活面板无自动化断言**：`source_bar` 的「保存到电脑…」用 `move_panel(..., activate: true)` 切到保存面板，
  这条路只有 API 阅读 + 截图（截图是默认激活态，证不了「从信息/调整切回保存」）。
- **预览冲突口径与执行口径不完全一致**：预览沿用引擎 plan 阶段「按文件大小快速判断」，
  执行阶段才逐字节复核；极小概率下预览说「会跳过」而实际会另存 `_1`（不会覆盖，安全但文案会偏）。
- **左栏无溢出滚动**：收藏/最近很多时底部可能被裁（改动前同限制）。
- **设备列表无热插拔更新**：启动时刷一次，插拔后需要重开或走 `RefreshRemovableDrives` 动作。
- **首版范围外**（计划 §6）：照片库、清卡、按日期归档、重命名模板、打开时多选零散文件。
