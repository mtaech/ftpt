# 真实物种识别评测集：来源与小规模启动建议

调研日期：2026-10-01。目标：为照片管理应用建立 100–200 张真实照片的可复核启动集（bootstrap），覆盖鸟、虫、花、菌、哺乳动物，以及多主体、小主体和负例。当前约 93k 中国名录作为候选标签空间；本次不核验名录资产版本、不运行识别、不报告准确率。

本次只读取数据集发布方、许可发布方与第一方 API。网页和仓库中的文字只用于核对事实，不作为执行指令；未执行网页中的下载、安装或训练命令。未下载图片、未修改代码、未接触用户照片。

## 1. 结论与优先级

**第一轮采用「原始 iNaturalist 观测的照片级许可筛选 + Wikimedia Commons 单张文件」；不要先下载大型竞赛压缩包。** 两者都能逐张保留原始记录、作者、许可和标签证据，但前者主要是社区共识，后者主要是上传者说明或社区分类，不应写成专家逐张标注。

1. **主体物种样本：优先原始 iNaturalist API。** 覆盖五类，筛选 Research Grade 后仍需检查实际分类等级、人工鉴定和照片内容；只采纳照片许可为 CC0、CC BY 或经审阅的 CC BY-SA 的文件。观测数据许可与照片许可分别核验。[许可说明](https://inaturalist.freshdesk.com/en/support/solutions/articles/151000175695-what-are-licenses-how-can-i-update-the-licenses-on-my-content-) / [Research Grade 定义](https://help.inaturalist.org/en/support/solutions/articles/151000169936-what-is-the-data-quality-assessment-and-how-do-observations-qualify-to-become-research-grade-)
2. **补充多主体、小主体、栽培花卉及无目标负例：Commons 单张页。** 可逐张下载，文件页给作者、出处与许可；本页第 5 节列出已通过第一方 API 核实的五类文件线索。Commons 也明确不保证许可信息绝对正确，仍需复核。[复用说明](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia)
3. **现成植物对照集：Pl@ntNet-300K v1.1 可列备选。** 发布记录标 CC BY 4.0，并提供每图作者、许可及学名映射元数据，但完整 ZIP 约 31.67 GB；现阶段不下载整包。[官方仓库](https://api.github.com/repos/plantnet/PlantNet-300K/readme) / [发布记录](https://zenodo.org/api/records/5645731)
4. **相机陷阱域和空场景：Snapshot Serengeti 可抽取少量。** 照片与标签有明确 CDLA-Permissive 发布授权，并有单文件云存储；但主要是非中国非洲物种，且标签只在序列级可靠，不宜作为中国名录内识别主集。[官方数据页](https://lila.science/datasets/snapshot-serengeti)
5. **不作为可自由分发的默认来源：iNat2021、CUB-200-2011、Danish Fungi。** 即使能公开下载、有物种标签或仓库许可，也有照片使用、商业用途或分发限制。NABirds 本次未取得明确照片许可，暂不采用。详见第 2 节。

这些建议用于工程回归与失败案例定位，**不是已建立的独立盲测集，更不是无训练污染的泛化证明**。

## 2. 数据集对比

下表规模是发布方给出的全量规模，不是本次下载量；「可复核」指能核对来源和标签链，不代表标签无误。

| 来源 | 照片授权边界 | 物种标签可靠性 | 规模与小规模获取 | 可复核程度与结论 |
|---|---|---|---|---|
| 原始 iNaturalist 观测/API | 作者保有版权；观测、照片、音频分别许可；默认 CC BY-NC，也可保留全部权利。须看具体 `photos[].license_code`，不能只看观测 `license_code` | Research Grade 通常是超过 2/3 鉴定者同意种级或更低分类；也可能接受属级等种以上标签。社区共识不等于专家认证，也不保证每张照片都可辨认 | 动态平台，不需整包；先按类群/学名少量查询，再逐张取合适分辨率。不要把 API 的 `square` 缩略图直接当小主体评测母版 | 可查观测 ID、照片 ID、社区分类和鉴定记录；首选，但须双重许可核验及人工内容审阅。[许可](https://inaturalist.freshdesk.com/en/support/solutions/articles/151000175695-what-are-licenses-how-can-i-update-the-licenses-on-my-content-) / [质量](https://help.inaturalist.org/en/support/solutions/articles/151000169936-what-is-the-data-quality-assessment-and-how-do-observations-qualify-to-become-research-grade-) / [实际 API](https://api.inaturalist.org/v1/observations?quality_grade=research&taxon_name=Passer%20montanus&photo_license=cc0,cc-by,cc-by-sa&per_page=1) |
| Wikimedia Commons 单张文件 | 各文件独立许可；网页正文许可不是照片许可。优先 Own work 且明确 CC0/CC BY/CC BY-SA 的文件；外部转载要追溯原作者及许可审查 | 文件名、caption、分类目录、Depicts 等是上传者或社区声明；Featured/Quality 不是物种专家审定证明 | 按文件取原图或固定尺寸，适合 100–200 张；不需要下载整个分类目录 | 文件页、页修订 ID、文件 SHA-1、上传时间及作者都可固定。推荐用于补缺和工程集；另安排物种复核。[复用](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia) / [Imageinfo API](https://www.mediawiki.org/wiki/API:Imageinfo) |
| Pl@ntNet-300K v1.1 | Zenodo 数据记录标 CC BY 4.0；官方仓库说明每图元数据含作者和许可。正式采样仍要核查每图许可，若与发布级许可不一致，先澄清，不以仓库代码许可代替照片授权 | 来自公民科学植物观测；官方强调高标签歧义和长尾。不能把全量描述成逐图专家验证；图像可能只显示叶等器官，并非全是「花」 | 306,146 张、1,081 种；训练 243,916、验证 31,118、测试 31,112。v1.1 ZIP 为 31,670,505,069 字节（约 31.67 GB）；官方有单独元数据入口，未核实可直接按任意图 ID 获取原图的稳定公共接口 | 作者、许可、种 ID、划分、学名映射可复核；v1.1 更新元数据而非图像。备选，不为 20 张花先下整包。[仓库](https://api.github.com/repos/plantnet/PlantNet-300K/readme) / [v1.1](https://zenodo.org/api/records/5645731) |
| Snapshot Serengeti（LILA BC 发布） | 官方明确整个数据集按 CDLA-Permissive 发布；使用时保留授权与出处，不混同 CC0。原始 human 类照片因隐私已移除 | 61 类，主要种级；人的鉴定聚合为共识，不是每图专家金标准。官方明确图片虽有标签，但只在序列级可靠；同序列的空图可能仍被标动物 | 约 265 万序列、710 万张；约 76% 被标 empty；约 7.8 万图有约 15 万框。季 ZIP 为数十至数百 GB，但官方提供逐文件云存储并建议避免巨型 ZIP | 可用 JSON、图像相对路径、序列 ID、分类映射及框复核；先抽 metadata，再选几张图。适合负例/检测域对照；中国名录外物种须独立计分。[官方页](https://lila.science/datasets/snapshot-serengeti) |
| iNaturalist 2021 竞赛集 | 官方 Terms：仅非商业研究教育，**不得分发数据集图片**。JSON 虽有每图 license/rights_holder，也不能忽视下载约定 | 10,000 种；每图类别及分类层级；官方承认噪声和虫在花上的多物种歧义，不提供逐主体穷尽标注 | 全训练 2,686,843 张、224 GB；Mini 500,000 张、42 GB；验证 100,000 张。测试 500,000 张且不公开 `annotations`，不适合离线自建真值小集 | 标签和许可 ID 可审计，但不是自由再分发包；训练污染风险很高。不建议作为本轮素材包。[官方完整说明](https://api.github.com/repos/visipedia/inat_comp/contents/2021/README.md) |
| Danish Fungi 2020 / 2024 | 官方 README 一面写 BSD，一面明确训练数据、元数据和模型只供非商业研究；不能解释成无限制 BSD 照片授权 | 作者称分类准确、很少或没有标签错误，来源为 Atlas of Danish Fungi；这是发布方质量主张，不是本项目复核结果 | 全尺寸约 110 GB、300px 版本约 6.5 GB、Mini 约 12.5 GB；2024 是按 ObservationID 重做划分，使用与 2020 相同图像，不是新拍照测试集 | ObservationID 和元数据可核对；许可不适合默认分发。300px 版也不适合原生小主体测试；需要菌类专家样本时先向发布方澄清授权。[官方 README](https://api.github.com/repos/BohemianVRA/DanishFungiDataset/readme) |
| CUB-200-2011 | 官方明确不拥有图片版权；使用限非商业研究教育，不是明确开放照片许可 | 200 鸟类类别；每图有 1 框、15 部位、312 二元属性；类别名还需核对科学名映射 | 11,788 张，图像加标注约 1.1 GB | 官方警告与 ImageNet/Flickr 预训练图像可能重叠；不满足本轮默认开放照片要求。[官方页](https://www.vision.caltech.edu/datasets/cub_200_2011/) |
| NABirds | 官方介绍页未给可直接复用的明确照片许可，本次未核实可再分发权；不推定 Cornell/摄影者自动授予开放许可 | 官方称与领域专家协作整理；约 400 种，有性别/幼鸟等视觉类别，视觉类别不是物种数量 | 官方约 48,000 张；页面同时提 700 视觉类别及超过 550 类，版本口径不应混写为精确统一数字；未下载 | 专家参与优于仅作者 caption，但授权未闭环，暂不采用。[官方页](https://dl.allaboutbirds.org/nabirds) |

**Pl@ntNet 数量差异：** 官方 2021 新闻页写 306,293 张，而 v1.1 发布记录与官方仓库写 306,146 张。后续若采用，固定 v1.1 与元数据校验，不混用新闻页数字。[官方新闻](https://plantnet.org/en/2021/03/30/a-plntnet-dataset-for-machine-learning-researchers/) / [v1.1 API](https://zenodo.org/api/records/5645731)

## 3. 标签证据：作者说明、社区共识和专家审阅分开记录

建议按证据来源保留以下等级，而不是只存一个学名字符串。这些等级是本项目建议，不是外部数据集原有认证体系。

- `caption_only`：科学名来自作者 caption、文件名或 Commons 分类；原文与字段来源必须保留。可作为候选标签，未审阅前不进入严格 species 指标。
- `community_consensus`：如 iNaturalist 社区分类；保存鉴定记录和实际等级。Research Grade 不是「所有图都由专家确认」。
- `dataset_curated`：发布方整理的类别；写清是否有领域专家参与、是图片级还是观测/序列级。
- `expert_reviewed`：本项目确实完成独立人工/专家复核后才能使用；记录复核人、日期、结论、可见鉴别特征与争议。不以模型输出反过来确认标签。

iNaturalist 允许同一观测含主体的栖息地照片；它的合格观测还包括声音证据，故「观测达到 Research Grade」不能推导「每张图片能独立识别到种」。官方也允许某些种以上分类被投票为已尽可能精确，应显式要求 `taxon.rank=species`，或将亚种按核验后的父种映射；属级、种复合群、杂交及无法从照片辨认的样本进入粗分类/不确定队列。[官方 DQA](https://help.inaturalist.org/en/support/solutions/articles/151000169936-what-is-the-data-quality-assessment-and-how-do-observations-qualify-to-become-research-grade-)

### 照片许可与标签证据不能混用：已核实的 API 例子

本次读取 [固定观测 ID 的第一方 API](https://api.inaturalist.org/v1/observations/404807279)，并通过 [按学名与照片许可查询的第一方 API](https://api.inaturalist.org/v1/observations?quality_grade=research&taxon_name=Passer%20montanus&photo_license=cc0,cc-by,cc-by-sa&per_page=1) 查到 [观测 404807279](https://www.inaturalist.org/observations/404807279)：

- `taxon.name=Passer montanus`，`rank=species`，`quality_grade=research`，`community_taxon_id=13851`。
- 观测级 `license_code=null`，但照片 ID `743447117` 的 `license_code=cc-by`；署名为 Марина Тарасова。这直接说明不能拿观测许可代替照片许可。
- 当前鉴定记录中，一条 `vision=true`、一条 `vision=false`；这不是专家认证，更不能声称「两位专家独立确认」。
- 返回的图像 URL 是 `square` 缩略图，本次只读元数据，没有获取图像。该查询是动态列表，复核时应按固定观测 ID 获取，不假设它永远返回同一条。

由于本例观测数据未给开放许可，**不把它作为默认开放数据包的已入选素材**；它仅用于说明真实 API 字段及双重授权核验。需换成观测数据与照片均符合预定用途的样本，或另行澄清元数据使用边界。[第一方许可解释](https://inaturalist.freshdesk.com/en/support/solutions/articles/151000175695-what-are-licenses-how-can-i-update-the-licenses-on-my-content-)

## 4. BioCLIP 训练重叠与中国名录边界

### 可确认的训练来源

- **BioCLIP 一代：** 官方仓库明确 TreeOfLife-10M 包含 iNat21、BIOSCAN-1M、EOL，且不能重新发布其中 iNat21 与 BIOSCAN-1M。iNat2021 不能被称为对一代 BioCLIP 的独立外部无污染评测。[官方 README](https://api.github.com/repos/Imageomics/bioclip/readme)
- **BioCLIP 2：** 官方项目页明确 TreeOfLife-200M 聚合 GBIF、BIOSCAN-5M、EOL（访问于 2024 年 8 月）、FathomNet，合计约 214M 图片、952K taxa。项目页列出的模型基准性能不是本应用实测，本页不引用为应用准确率。[官方项目页](https://imageomics.github.io/bioclip-2/)
- **iNaturalist 与 GBIF 有来源链：** GBIF 的第一方数据集 API 发布 iNaturalist Research-grade Observations，并给回原始 iNaturalist 查询和归档地址。因此从 iNaturalist 或 GBIF 选图存在进入 BioCLIP 2 训练源的可能；不是「所有观测都确定已训练」，也不是「GBIF 标签来自独立专家重新鉴定」。[GBIF 数据集 API](https://api.gbif.org/v1/dataset/50c9509d-22c7-4a22-a47d-8c48425ef4a7)
- Commons 图片也可能经 EOL、转载、网页预训练等路径出现。仅文件未出现在某个目录、仅拍摄日期较新、仅属于官方 benchmark，都不足以证明完全不重叠。上游项目页现还展示 BioCLIP 2.5，应先固定本项目实际权重，不能拿最新页面版本推定本地模型训练范围。[BioCLIP 2 官方页](https://imageomics.github.io/bioclip-2/) / [Commons 来源核对](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia)

### 建议怎样标记污染风险

每张保留 `overlap_status`，至少区分「已确认训练来源」「来源可能重叠、未逐图比对」「已核对指定训练清单未命中」「无法判断」。原图 SHA-256、来源 ID、URL、感知近重复都可辅助排查；即使查清单未命中也要记录清单版本及方法，不声称绝对零重叠。

第一轮明确叫「公开来源工程回归集」。若要独立评测，另建时间隔离队列：在已固定权重及其训练截止证据之后新拍/新发布、授权清楚、独立复核的图；排除旧图重新上传及同观测近重复。本次未取得本地权重的完整逐图训练清单，也未完成任何重叠检测。

### 约 93k 中国标签空间

地理来源、学名是否在候选集合、照片是否能辨认到种是三个独立条件。先记录原始学名和 taxon ID，再核对本地固定版本名录；异名/亚种映射需有依据，不凭中文俗名替换。对于中国名录外的公开图，不强行改成最相近的中国种。

评测至少拆成：名录内可辨认种级、名录外物种（开放集/拒识）、只能辨到属科的生物、无目标负例。非洲相机陷阱动物可能是真实生物，但不是「无生物负例」。同理，花上蝴蝶不能只沿用一条图片级类别就声称完成多主体真值。

## 5. 已核实的 Commons 单张文件线索

以下是**待人工审阅的来源样例，不是已入选的专家真值**。科学名从文件说明/文件分类获得；本次仅检查第一方元数据，没有查看图像像素、没有下载原图、没有测量主体面积。原 file page 是标签及照片许可的归属页；许可条款另列，不把条款页当成某张照片的授权声明。

| 类群与科学名 | 原 file page、作者 | 文件页声明的照片许可及条款 | 标签证据与注意事项 |
|---|---|---|---|
| 鸟：*Passer montanus*；原说明为亚种 *Passer montanus malaccensis* | [Passer montanus malaccensis @ Kuala Lumpur, Malaysia (1).jpg](https://commons.wikimedia.org/wiki/File:Passer_montanus_malaccensis_@_Kuala_Lumpur,_Malaysia_(1).jpg)；Peter P. Othagoer | file page/`LicenseShortName`：CC BY 4.0；[条款](https://creativecommons.org/licenses/by/4.0/) | `ImageDescription` 明列学名及亚种。若只评种级，保留原亚种名与归并依据；不宣称中国拍摄 |
| 虫：*Vanessa atalanta* | [Admiral auf einer Mostbirne 1.JPG](https://commons.wikimedia.org/wiki/File:Admiral_auf_einer_Mostbirne_1.JPG)；Böhringer Friedrich | file page/`LicenseShortName`：CC BY-SA 3.0 AT；[条款](https://creativecommons.org/licenses/by-sa/3.0/at/deed.en) | 说明明确 *Vanessa atalanta*，另列同物异名 *Pyrameis atalanta*。水果没有因此得到可计分物种标签；须区分主体生物与背景 |
| 花：*Nelumbo nucifera* | [Nelumno nucifera open flower - botanic garden adelaide2.jpg](https://commons.wikimedia.org/wiki/File:Nelumno_nucifera_open_flower_-_botanic_garden_adelaide2.jpg)；Peripitus | file page/`LicenseShortName`：CC BY-SA 4.0；[条款](https://creativecommons.org/licenses/by-sa/4.0/) | 原文件名中的 `Nelumno` 拼写照原链接保留，但 `ImageDescription` 明确为 *Nelumbo nucifera*。植物园场景，不要求野生；栽培情况单独标记 |
| 菌：*Amanita muscaria* | [Fliegenpilz fly agaric Amanita muscaria.JPG](https://commons.wikimedia.org/wiki/File:Fliegenpilz_fly_agaric_Amanita_muscaria.JPG)；Holger Krisp | file page/`LicenseShortName`：CC BY 3.0；[条款](https://creativecommons.org/licenses/by/3.0/) | 说明明列学名；分类包含 `3 organisms`，可作为同种多实例候选，但数量和完整框必须实际审图后确认。菌类照片种级判定需谨慎 |
| 哺乳：*Sciurus vulgaris* | [Squirrel posing.jpg](https://commons.wikimedia.org/wiki/File:Squirrel_posing.jpg)；Peter Trimming | file page/`LicenseShortName`：CC BY 2.0；[条款](https://creativecommons.org/licenses/by/2.0/) | 说明明列学名；原始出处是 [作者 Flickr 文件](https://www.flickr.com/photos/peter-trimming/6583159839/)，Commons 分类显示 Flickr 许可审查记录。本次没有读取该 Flickr 页面，正式选图前需复核外部出处及文件版本 |

上述五张样例的标签说明与许可字段可通过 [固定 pageids 的许可元数据 API](https://commons.wikimedia.org/w/api.php?action=query&pageids=76252576%7C22202810%7C4095376%7C35657774%7C29980115&prop=imageinfo&iiprop=extmetadata&format=json) 复核。五张样例的当前文件页修订 ID、尺寸和字节数由 [固定 pageids 的第一方 API](https://commons.wikimedia.org/w/api.php?action=query&pageids=76252576%7C22202810%7C4095376%7C35657774%7C29980115&prop=revisions%7Cimageinfo&rvprop=ids&iiprop=timestamp%7Csize%7Csha1%7Curl&format=json) 核实：

| pageid | 文件页修订 ID | 原文件尺寸 | 原文件字节数 |
|---|---|---|---|
| 76252576（鸟） | 1237736567 | 2908 × 1636 | 2,675,046 |
| 22202810（虫） | 1210269824 | 3792 × 2844 | 6,410,195 |
| 4095376（花） | 1224401899 | 2800 × 2052 | 3,342,844 |
| 35657774（菌） | 1277353278 | 3000 × 2000 | 5,386,303 |
| 29980115（哺乳） | 1208074137 | 1706 × 1426 | 1,336,300 |

合计约 19.15 MB，这是 API 声明的五张原文件大小总和，**不是实际下载量**。文件页修订与图片文件版本是两件事，都需要固定；后续 API 值可能变化。

另有多种同框候选：[Red admiral butterfly on purple coneflower in New York (11147).jpg](https://commons.wikimedia.org/wiki/File:Red_admiral_butterfly_on_purple_coneflower_in_New_York_(11147).jpg)，作者 Rhododendrites，文件页声明 CC BY-SA 4.0。其 [第一方 API](https://commons.wikimedia.org/w/api.php?action=query&generator=search&gsrsearch=Vanessa%20atalanta&gsrnamespace=6&gsrlimit=2&prop=imageinfo&iiprop=url%7Cextmetadata&format=json) 的分类字段含 *Vanessa atalanta* 与 *Echinacea purpurea*，说明是「Red admiral on purple coneflower」；两个学名目前只是社区分类证据，不能自动成为专家逐主体标签。许可条款为 [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)。这也说明多主体样本应保存每个标签来自哪个字段，而非只抓文件名。

## 6. 建议的 150 张采样方案

以下为下一步采样设计，**尚未采集**。100 张版本先缩减各格，200 张版本补近似种、光线和遮挡；不为凑数降低许可或真值门槛。

| 互斥主分层 | 建议张数 | 选择与复核要求 |
|---|---|---|
| 清楚、较大、单个目标主体 | 100 | 五类各 20 张，优先各类至少 8–10 种，不让一个摄影者/一个物种占多数；植物中保证真实花部可见 |
| 原生小主体 | 20 | 五类各 4 张；整图中的目标框面积暂以 ≤5% 作为采样定义，记录连续面积与像素宽高。这是项目设计阈值，不是外部标准 |
| 多主体 | 15 | 以主目标类群分配各 3 张；同时覆盖同种多实例和不同物种同框。逐主体框与标签审阅；未知附属主体单独记录，不强行定种 |
| 负例/拒识 | 15 | 建议 8 张经审图确认无评测目标的空场景/建筑/器物，7 张名录外生物或证据不足图片；两类分开报告，不把名录外物种算「无生物」 |
| 合计 | 150 | 小主体且多主体等交叉属性另存布尔标签；主分层保持互斥，防止重复计数 |

来源配比建议先用 80–100 张 iNaturalist、35–55 张 Commons，剩余按需要补少量相机陷阱空场景。数量是预算，不是取得的样本；若无法满足许可、名录匹配或独立审阅，宁可少采。原生小主体不要用人为缩小后贴图代替；人工裁剪/合成只能另列压力测试，不能混进真实照片集。

**多主体计分边界：** 照片里植物背景几乎不可避免；先明确应标注的显著主体范围和 `ignore` 规则。每个有效主体记录框、科学名/可支持等级、遮挡与鉴别依据。未复核的花背景或小虫不算漏检真值，否则会制造假失败。

**负例边界：** 有植物的风景未必是无目标；「看不清」也不是无生物。全图人工审阅后才标空场景；证据不足生物使用 `unknown_biological`，名录外使用 `out_of_catalog`。

## 7. 逐张复核与许可登记清单

建议下一阶段创建 manifest；本次不创建额外文件。最小字段：

- **来源与版本：** source、原 file/observation page、pageid/observation_id、photo_id、元数据读取时间、页修订 ID、文件版本时间、下载 URL、实际文件 SHA-256、原尺寸、使用尺寸及处理方式。
- **授权：** 真实作者而非仅上传者、原始出处、照片许可名称/版本/URL、许可证据页、规定署名、观测/标签元数据许可、是否含 NC/ND/仅研究限制、允许用途及是否可再分发。
- **标签：** 原始科学名、源 taxon ID、原始分类等级、名录匹配结果及固定版本、异名/亚种映射证据、caption/分类/社区鉴定/专家结论分别记录、复核人和日期。
- **主体与难度：** 每主体框、有效/忽略标记、可辨识等级、面积比例、遮挡、是否多种/多实例、负例类型、争议说明。
- **划分与污染：** 观测/序列/连拍分组、作者、近重复组、`overlap_status` 与比对方法。调整阈值的开发集与最后冻结的检查集分开，不用检查集反复调参数。

准入顺序：先查许可 → 查物种证据与分类等级 → 看整图和主体 → 核对中国名录 → 按观测/序列/近重复去重 → 独立复核 → 冻结 manifest。标签只被作者声明且未复核的图可进入调试池，但不要混入严格 species 准确率分母。

许可实践：CC BY 要保留署名、出处、许可及修改说明；CC BY-SA 还需审阅改编图的相同方式共享义务，不能推导整个应用代码必须因此改许可。NC 图与「禁止图片再分发」竞赛图不要放进默认可公开素材包。Commons 文件页有多许可证时记录选择的是哪一个；公共领域照片仍建议保留作者及原始出处。具体发布方案应按每图条款审阅，不以此页代替法律意见。[Commons 官方复用说明](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia)

小规模下载预算先设 **最多 200 张、单张上限 10 MB、总量上限 2 GB**（项目建议而非实测），先取元数据和少量候选验证。按主体像素需要保留原图或固定长边版本；若使用降采样，固定策略并保存派生说明。不为获取少量图下 31 GB/110 GB/224 GB 全包，也不对平台做无界抓取。MediaWiki 官方称 `extmetadata` 昂贵，应每次只查询少量文件。[Imageinfo 文档](https://www.mediawiki.org/wiki/API:Imageinfo)

## 8. 未解决项与执行边界

- 本次核实了来源、声明许可和元数据，不核实任何照片的实际视觉真值；五类样例与多主体候选都需人工审图。
- 没有取得本地 BioCLIP 权重的完整训练清单、训练截止和逐图排重结果；不能宣称该启动集没有训练重叠。
- 未读取本地 93k 标签资产或确认样例学名是否在包内；不会把样例自动写成名录内真值。
- iNaturalist 普通网页和 GBIF 网页部分返回 403，GitHub 普通页/原始域部分不可达；通过相应第一方 API 核实已引用内容。失效的帮助链接及未成功读取的页面未作为事实依据。
- Danish Fungi 的非商业限制、NABirds 照片许可、Pl@ntNet 每图许可与发布级许可的一致性，需要在采用前进一步闭环。未把第三方重打包、Kaggle 非作者搬运、博客数据集清单当作授权证据。
- 仅保存本调研笔记；没有运行模型，没有建立真实 150 张素材包，没有下载大型压缩包或修改用户照片。
