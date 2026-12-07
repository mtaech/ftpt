# 识别评测

评测工具只读图片与模型/名录，不写照片目录的识别记录或全局索引。核心计分在 [evaluation](../../crates/photo-recognize/src/evaluation.rs)，命令入口在 [recognition_eval](../../crates/photo-recognize/examples/recognition_eval.rs)。

## 运行

```bash
cargo run -p photo-recognize --example recognition_eval -- dataset/manifest.json results/baseline.json --data-root .
cargo run -p photo-recognize --example recognition_eval -- dataset/manifest.json results/zhejiang.json --data-root . --region 浙江省
cargo run -p photo-recognize --example recognition_eval -- dataset/manifest.json results/region-compare.json --data-root . --compare-region 浙江省
```

默认数据根是 PHOTO_DATA_DIR（非空）或开发仓库根；资产布局与发布包一致：models 与 data 并列。地区输入必须匹配已支持的省名，空字符串表示全国。地区资产可选：报告同时写 requestedRegion 与 regionFilterActive，过滤未激活不能声称地区策略生效。

输出路径必须不存在。报告先写目标同目录临时文件并同步，再以 noclobber 提交，不覆盖已有报告。清单或初始化失败退出非零且不制造模型成功报告；逐样本系统错误仍写完整报告并退出 1。分类错判不是程序错误，准确率未设发布阈值，因此错判不自动使命令退出非零。

## 清单与标注

[清单示例](manifest.example.json) **只是待替换模板，不是已标注数据集**。示例照片不存在，annotationSource 与 license 的 REPLACE 必须替换，框坐标也必须重新人工测量；不拿这些假定输入跑真实准确率。

字段采用 camelCase，枚举采用明确的 PascalCase：

- schemaVersion 必须为 1，name 非空，kind 必须显式为 RealPhotographs 或 SyntheticTest。
- samples 非空，每项 id 和 path 唯一。相对 path 以清单所在目录为基准，也支持绝对路径。相同 canonical 文件不能重复列入。
- group 是统计分组，建议鸟/虫/花/菌/哺乳/负例分别分组，并把 Species / Genus / Family 真值级别分开，避免把属级命中混称物种准确率。保留组 __all__ 禁止作为样本组名。
- annotationSource 写原科学识别出处、标注者与复核方法；license 写实际原图许可或拥有者授权。没有可靠种级标签时用 Genus/Family，不能从本工具预测反过来生成真值。
- negative=true 表示人工确认没有生物主体，expected 必须为空；正样本必须给 expected。
- expected 每项是一个可确认主体；rank 为 Species/Genus/Family，latinNames 是明确可接受的学名及经审核的同物异名，不自动推断词典别名。
- bbox 可选，使用归一化的 x1/y1/x2/y2，必须有限、0..1、正面积。无框不算框漏检；不同个体同种应分别列真值，不能复用一个输出主体来充当多只。

建议首批 100～200 张，有独立真实拍摄来源，按类群与难度分层：大/小主体、多主体、遮挡、背景干扰、宠物与地区边缘鸟种。标注者与复核者分开；不确定种级就降级或排除。保留原图许可、来源页和版本，避免从同一连拍或同一网络图片复制很多次充当独立样本。报告会列出重复输入字节哈希；公开图片可能与模型训练重叠，不能据此声称个人相机照片上的泛化能力。

## 指标定义

- Top1 是每个输出主体的 taxon；Top5 是它加 **原排名前四个候选**，未映射列仍占排名，不往后找有效候选凑五个。
- Taxon 按 rank 匹配：Species 比学名，Genus 优先七级 ranks 的属位，缺失时仅按双名首词回落；Family 缺失时不猜测。
- 正样本采用最大基数一对一匹配，输出主体与真值最多各计一次。top1ObjectRecall / top5ObjectRecall 是期望主体的命中比例；completeTop1PhotoRate 是整张图所有期望主体都命中的比例。它们并非未标注图中所有额外主体的 precision。
- 框按管线输出主体与真值框一对一匹配，IoU ≥ 0.5 为命中。管线包含无检测框时的整图回退，因此 outputBoxRecallIou05 **不能叫原始 org_det 检出率**。
- 负例只要有 top1 物种结论就计 false positive，不把相似度当正确概率，也不新增硬拒识阈值。
- 系统错误不是正确拒识：正样本计 miss 且不给完整通关；负例不进入有效拒识分母，并单列 systemErrors。
- 现有管线把系统故障**封装在 Ok(Recognition) 里**：解码/资源失败是 `Assets`，检测推理失败与分类器返回 Err 是 `Classification`（多主体时顶层 failure 可能是 None，因此还要逐主体检查）。评测适配器会把这两类归一成系统错误；业务结果 `Mapping`（分类成功但名录映射不上）与 `Detection`（无检测框，含整图回退）仍是正常业务结论，不计系统错误。
- 无该类真值/无有效负例等指标输出 null，不输出容易误读的 0% 或 100%。
- P50/P95 使用 nearest-rank，单张时间涵盖解码/检测/分类/映射的墙钟耗时，初始化单列。地区比较按同清单顺序先跑基线，再释放识别器并装配对照；缓存/温度可能影响时间，不把这当随机化性能试验。

## 报告与地区对照

报告包含完整标注清单、清单 SHA-256、输入/模型/名录/文本 embedding/版本数据 SHA-256、请求地区与实际激活状态、逐样本 Recognition/error/score、总体及按组统计、failedSampleIds。failedSampleIds 包括命中/框漏检、负例物种结论或系统错误，供人工回看。

地区对照列出完整 Top1 图片命中改善/退步、主物种变化、部分主体匹配数变化、负例 FPR 改善/退步。带系统错误的样本不归因于地区策略，单列 excluded IDs。对照结果只说明该数据集的端到端差异，不保证所有地区先验都正确。

路径和来源可能包含个人信息，分享报告前审阅。评测期间保持图片与资产不变；图像解码、OS 缓存与硬件差异会影响耗时。

## Replay 与测试

Replay 读取已有原生 Recognition 或错误结果，仅用于计分复核或离线对照，**不会调用模型**，报告明确 mode=Replay。不可与 region/compare-region 混用。

```bash
cargo run -p photo-recognize --example recognition_eval -- dataset/manifest.json results/replay.json --replay dataset/predictions.json
cargo test -p photo-recognize evaluation::tests
cargo test -p photo-recognize --example recognition_eval
cargo build -p photo-recognize --example recognition_eval
python scripts/evaluation_smoke.py --binary target/debug/examples/recognition_eval --data-root . --model
```

Replay JSON 需 schemaVersion=1、非空 provenance、results；每项包含 id、elapsedMs、recognition 与 error，后二者恰有一个非空，id 集合须与清单一致。Recognition 使用 [domain 原生结构](../../crates/photo-domain/src/domain.rs)，不手工简化字段。

[工具链冒烟脚本](../../scripts/evaluation_smoke.py) 自建两张程序纹理，明确 kind=SyntheticTest、negative=true。它验证真实模型/地区对照可运行、报告不覆盖、错误非零、源图 SHA 不变且不创建 .pt；它 **不是鸟类/植物准确率测试**。当前纹理被真实模型给出物种结论，按定义负例 FPR=2/2；这不是把相似度当正确概率，也不是对真实背景照片误报率的估计。

脚本还覆盖两条容易造假的路径：① 回放一条 `NeedsReview(Assets)` 的原生结果，必须按系统故障退出非零；② 真实模型对照必须断言全国 `regionFilterActive=false`、对照地区 `regionFilterActive=true` 且 `regionDataSignature` 存在——`bird_regions.json` 缺失时 BioCLIP 会静默回退全国，两轮预测相同并不能证明地区过滤生效。

## 首次真实照片基线（bootstrap）

[抓取脚本](../../scripts/fetch_eval_bootstrap.py) 按照片级许可（CC0 / CC BY / CC BY-SA）从 iNaturalist 第一方 API 取回 34 张真实照片，覆盖鸟 8 / 虫 7 / 花 8 / 菌 5 / 兽 6，全部为 Research Grade 种级观测、非圈养、至少 2 条鉴定。逐张署名与观测链接见素材目录的 ATTRIBUTION.txt（素材在 data/ 下，不入库）。两张过小的下载被脚本拒绝入样，记录在 SKIPPED.txt。

```bash
python scripts/fetch_eval_bootstrap.py --out data/evaluation/bootstrap --per-species 2
cargo run -p photo-recognize --example recognition_eval -- data/evaluation/bootstrap/manifest.json docs/benchmarks/eval-bootstrap-national.json --data-root .
cargo run -p photo-recognize --example recognition_eval -- data/evaluation/bootstrap/manifest.json docs/benchmarks/eval-bootstrap-compare-zhejiang.json --data-root . --compare-region 浙江省
```

| 指标 | 全国 | 浙江省过滤 |
|---|---:|---:|
| Top-1 主体命中 | 73.5%（25/34） | 76.5%（26/34） |
| Top-5 主体命中 | 88.2%（30/34） | — |
| 整图 Top-1 全对 | 73.5% | — |
| 单张 P50 / P95 | 376 / 1126 ms | — |

分组 Top-1：虫 7/7、菌 4/5、鸟 6/8、花 6/8、兽 2/6。失败样本 ID 记录在报告的 failedSampleIds。

**地区过滤确实在工作**：全国模式下白头鹎（Pycnonotus sinensis）被判成台湾鹎（Pycnonotus taivanus，台湾特有种），启用浙江省过滤后该样本被纠正，正是用户反馈的「本地没有的鸟也推荐给我」。

必须同时说明的限制：

- 标签是 **iNaturalist 社区共识**，本项目没有逐张目视复核；不等于专家标注。
- 这些物种在 GBIF / EOL 等 BioCLIP 训练来源中大量存在，**训练重叠很可能抬高数字**，不能当作相机照片上的泛化能力。
- N=34、全部为正样本、无 bbox 真值：没有负例误报率，框指标为 null。
- 时延是开发构建（含部分 crate 的 opt-level=3），不是发布构建数字。
- 品类仍是常见物种，未覆盖小主体、遮挡、多主体与地区边缘鸟种。

当前已经有计分单测、CLI/报告安全测试、真实模型工具链冒烟，以及一份可复现的真实照片 bootstrap 基线。它**不是**生产准确率，也不是无训练污染的独立测试集。

