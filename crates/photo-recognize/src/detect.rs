//! 主体检测（双模型融合：通用生物检测 `org_det.onnx` + 专职鸟/哺乳动物 `bird_det.onnx`）：
//! 640×640 等比 LetterBox（114 灰边居中填充）→ RGB/255 归一化 NCHW（两模型共用同一份张量）
//! → ONNX 推理 → 反算回原图归一化坐标 → 跨片/跨模型融合与去重。
//!
//! ## 双检测器分工
//!
//! 1. `org_det.onnx`（Ultralytics YOLOv8s-OIV7，OpenImages V7 601 类闭集）：
//!    输出 `[1, 605, 8400]`（未内置 NMS，每列 `[cx,cy,w,h, 601×class_prob]`），
//!    通过 153 类生物白名单映射到 19 个粗生物类群（花、虫、菌、爬行、两栖、鱼、甲壳、软体、
//!    松鼠等哺乳、鸟、植物/树/果），负责全生物界通用定位；同时向下兼容旧版 YOLOE-26s-seg
//!    `[1, N, 38]` 输出格式。
//! 2. `bird_det.onnx`（Ultralytics YOLO11s COCO 闭集，可选资产）：
//!    输出 `[1, 84, 8400]`（未内置 NMS，每列 `[cx,cy,w,h, 80×class_prob]`），
//!    只取 COCO `bird(14)` → `"bird"` 与哺乳动物 `15..=23` → `"mammal"`，按类做 IoU=0.45 NMS，
//!    专职补齐 OpenImages 模型在密集群鸟（易出 `IsGroupOf` 群体大框）与水鸟上的短板。
//!    缺失时优雅降级仅用 `org_det.onnx`。

use std::cmp::Ordering;

use image::{DynamicImage, GenericImageView};
use ort::session::Session;
use ort::value::TensorRef;

use photo_domain::BBox;

use crate::RecognizeError;

/// 通用生物检测模型文件名（YOLOv8s-OIV7，必需，随包分发）
pub const MODEL_FILE: &str = "org_det.onnx";

/// 专职鸟类/哺乳动物高召回检测模型文件名（YOLO11s COCO，可选随包分发）
pub const BIRD_MODEL_FILE: &str = "bird_det.onnx";

/// 模型输入尺寸（`org_det` 与 `bird_det` 均为 640×640，共用同一份 LetterBox 张量）
const INPUT_SIZE: usize = 640;

/// LetterBox 填充灰度（Ultralytics 标准 114/255）
const LETTERBOX_PAD_VAL: f32 = 114.0 / 255.0;

/// `org_det` 分数阈值
const SCORE_THRESHOLD: f32 = 0.25;

/// `org_det`（YOLOv8s-OIV7）单帧同类 NMS IoU 阈值
const OIV7_NMS_IOU: f32 = 0.45;

/// OpenImages V7 类别总数与输出通道数（4 框坐标 + 601 类概率 = 605）
const OIV7_NUM_CLASSES: usize = 601;
const OIV7_CHANNELS: usize = 4 + OIV7_NUM_CLASSES;

/// `bird_det`（YOLO11s COCO）分数阈值
const BIRD_DET_SCORE_THRESHOLD: f32 = 0.25;

/// `bird_det` 单帧同类 NMS IoU 阈值（与 Ultralytics 默认一致，保留密集群鸟独立框）
const BIRD_DET_NMS_IOU: f32 = 0.45;

/// COCO 类别号：14 = bird；15..=23 = cat/dog/horse/sheep/cow/elephant/bear/zebra/giraffe
const COCO_BIRD_CLASS: usize = 14;
const COCO_MAMMAL_CLASSES: std::ops::RangeInclusive<usize> = 15..=23;
const COCO_MIN_CHANNELS: usize = 4 + 24;

/// `CLASS_NAMES` 中对应的粗类 id
const CLASS_ID_ANIMAL: usize = 0;
const CLASS_ID_BIRD: usize = 1;
const CLASS_ID_MAMMAL: usize = 2;
const CLASS_ID_REPTILE: usize = 3;
const CLASS_ID_AMPHIBIAN: usize = 4;
const CLASS_ID_FISH: usize = 5;
const CLASS_ID_INSECT: usize = 6;
const CLASS_ID_SPIDER: usize = 7;
const CLASS_ID_CRUSTACEAN: usize = 8;
const CLASS_ID_MOLLUSK: usize = 9;
const CLASS_ID_WORM: usize = 10;
const CLASS_ID_PLANT: usize = 11;
const CLASS_ID_FLOWER: usize = 12;
const CLASS_ID_TREE: usize = 13;
const CLASS_ID_FRUIT: usize = 15;
const CLASS_ID_MUSHROOM: usize = 17;

/// 旧版 YOLOE-26s-seg 单行通道数 = 4（框）+ 1（conf）+ 1（cls）+ 32（掩码系数），向下兼容保留
const ROW_LEN: usize = 38;

/// OpenImages V7 601 类中的 153 个生物类 → 本系统 19 粗类白名单映射。
///
/// 类别号严格对应 Ultralytics 官方 `yolov8s-oiv7` ONNX `names` 元数据（0..600）；
/// 非生物类（人、建筑、车辆、器皿、玩具 `Teddy bear`、装饰 `Christmas tree`、化石/玩具 `Dinosaur` 等）
/// 一律不在白名单内，推理后直接跳过。
pub(crate) const OIV7_BIO_CLASS_MAP: &[(usize, usize)] = &[
    // 鸟类 CLASS_ID_BIRD (18)
    (49, CLASS_ID_BIRD),  // Bird
    (51, CLASS_ID_BIRD),  // Blue jay
    (84, CLASS_ID_BIRD),  // Canary
    (108, CLASS_ID_BIRD), // Chicken
    (174, CLASS_ID_BIRD), // Duck
    (176, CLASS_ID_BIRD), // Eagle
    (184, CLASS_ID_BIRD), // Falcon
    (225, CLASS_ID_BIRD), // Goose
    (320, CLASS_ID_BIRD), // Magpie
    (358, CLASS_ID_BIRD), // Ostrich
    (361, CLASS_ID_BIRD), // Owl
    (371, CLASS_ID_BIRD), // Parrot
    (379, CLASS_ID_BIRD), // Penguin
    (416, CLASS_ID_BIRD), // Raven
    (479, CLASS_ID_BIRD), // Sparrow
    (508, CLASS_ID_BIRD), // Swan
    (560, CLASS_ID_BIRD), // Turkey
    (596, CLASS_ID_BIRD), // Woodpecker
    // 哺乳动物 CLASS_ID_MAMMAL (51)
    (5, CLASS_ID_MAMMAL),   // Alpaca
    (9, CLASS_ID_MAMMAL),   // Antelope
    (11, CLASS_ID_MAMMAL),  // Armadillo
    (28, CLASS_ID_MAMMAL),  // Bat (Animal)
    (33, CLASS_ID_MAMMAL),  // Bear
    (69, CLASS_ID_MAMMAL),  // Brown bear
    (71, CLASS_ID_MAMMAL),  // Bull
    (81, CLASS_ID_MAMMAL),  // Camel
    (91, CLASS_ID_MAMMAL),  // Carnivore
    (96, CLASS_ID_MAMMAL),  // Cat
    (99, CLASS_ID_MAMMAL),  // Cattle
    (106, CLASS_ID_MAMMAL), // Cheetah
    (152, CLASS_ID_MAMMAL), // Deer
    (160, CLASS_ID_MAMMAL), // Dog
    (163, CLASS_ID_MAMMAL), // Dolphin
    (179, CLASS_ID_MAMMAL), // Elephant
    (206, CLASS_ID_MAMMAL), // Fox
    (215, CLASS_ID_MAMMAL), // Giraffe
    (219, CLASS_ID_MAMMAL), // Goat
    (235, CLASS_ID_MAMMAL), // Hamster
    (239, CLASS_ID_MAMMAL), // Harbor seal
    (246, CLASS_ID_MAMMAL), // Hedgehog
    (251, CLASS_ID_MAMMAL), // Hippopotamus
    (255, CLASS_ID_MAMMAL), // Horse
    (282, CLASS_ID_MAMMAL), // Jaguar (Animal)
    (288, CLASS_ID_MAMMAL), // Kangaroo
    (297, CLASS_ID_MAMMAL), // Koala
    (307, CLASS_ID_MAMMAL), // Leopard
    (313, CLASS_ID_MAMMAL), // Lion
    (319, CLASS_ID_MAMMAL), // Lynx
    (321, CLASS_ID_MAMMAL), // Mammal
    (327, CLASS_ID_MAMMAL), // Marine mammal
    (340, CLASS_ID_MAMMAL), // Monkey
    (343, CLASS_ID_MAMMAL), // Mouse
    (346, CLASS_ID_MAMMAL), // Mule
    (359, CLASS_ID_MAMMAL), // Otter
    (366, CLASS_ID_MAMMAL), // Panda
    (387, CLASS_ID_MAMMAL), // Pig
    (398, CLASS_ID_MAMMAL), // Polar bear
    (402, CLASS_ID_MAMMAL), // Porcupine
    (411, CLASS_ID_MAMMAL), // Rabbit
    (412, CLASS_ID_MAMMAL), // Raccoon
    (418, CLASS_ID_MAMMAL), // Red panda
    (422, CLASS_ID_MAMMAL), // Rhinoceros
    (443, CLASS_ID_MAMMAL), // Sea lion
    (452, CLASS_ID_MAMMAL), // Sheep
    (465, CLASS_ID_MAMMAL), // Skunk
    (488, CLASS_ID_MAMMAL), // Squirrel
    (534, CLASS_ID_MAMMAL), // Tiger
    (581, CLASS_ID_MAMMAL), // Whale
    (599, CLASS_ID_MAMMAL), // Zebra
    // 爬行动物 CLASS_ID_REPTILE (7)
    (142, CLASS_ID_REPTILE), // Crocodile
    (315, CLASS_ID_REPTILE), // Lizard
    (421, CLASS_ID_REPTILE), // Reptile
    (444, CLASS_ID_REPTILE), // Sea turtle
    (470, CLASS_ID_REPTILE), // Snake
    (544, CLASS_ID_REPTILE), // Tortoise
    (561, CLASS_ID_REPTILE), // Turtle
    // 两栖动物 CLASS_ID_AMPHIBIAN (1)
    (209, CLASS_ID_AMPHIBIAN), // Frog
    // 鱼类 CLASS_ID_FISH (5)
    (192, CLASS_ID_FISH), // Fish
    (221, CLASS_ID_FISH), // Goldfish
    (417, CLASS_ID_FISH), // Rays and skates
    (446, CLASS_ID_FISH), // Seahorse
    (451, CLASS_ID_FISH), // Shark
    // 昆虫 CLASS_ID_INSECT (9)
    (8, CLASS_ID_INSECT),   // Ant
    (35, CLASS_ID_INSECT),  // Bee
    (38, CLASS_ID_INSECT),  // Beetle
    (75, CLASS_ID_INSECT),  // Butterfly
    (98, CLASS_ID_INSECT),  // Caterpillar
    (167, CLASS_ID_INSECT), // Dragonfly
    (276, CLASS_ID_INSECT), // Insect
    (300, CLASS_ID_INSECT), // Ladybug
    (341, CLASS_ID_INSECT), // Moths and butterflies
    // 蛛形纲 CLASS_ID_SPIDER (3)
    (440, CLASS_ID_SPIDER), // Scorpion (Arachnida)
    (482, CLASS_ID_SPIDER), // Spider (Arachnida)
    (532, CLASS_ID_SPIDER), // Tick (Arachnida)
    // 甲壳类 CLASS_ID_CRUSTACEAN (4)
    (139, CLASS_ID_CRUSTACEAN), // Crab
    (279, CLASS_ID_CRUSTACEAN), // Isopod (Malacostraca)
    (316, CLASS_ID_CRUSTACEAN), // Lobster
    (459, CLASS_ID_CRUSTACEAN), // Shrimp
    // 软体动物 CLASS_ID_MOLLUSK (3)
    (362, CLASS_ID_MOLLUSK), // Oyster
    (469, CLASS_ID_MOLLUSK), // Snail
    (487, CLASS_ID_MOLLUSK), // Squid
    // 蠕虫 CLASS_ID_WORM (1)
    (597, CLASS_ID_WORM), // Worm
    // 通用动物/其他无脊椎 CLASS_ID_ANIMAL (7)
    (7, CLASS_ID_ANIMAL),   // Animal
    (102, CLASS_ID_ANIMAL), // Centipede (Chilopoda)
    (277, CLASS_ID_ANIMAL), // Invertebrate
    (284, CLASS_ID_ANIMAL), // Jellyfish (Cnidaria)
    (326, CLASS_ID_ANIMAL), // Marine invertebrates
    (454, CLASS_ID_ANIMAL), // Shellfish
    (491, CLASS_ID_ANIMAL), // Starfish (Echinodermata)
    // 植物 CLASS_ID_PLANT (14)
    (12, CLASS_ID_PLANT),  // Artichoke
    (39, CLASS_ID_PLANT),  // Bell pepper
    (67, CLASS_ID_PLANT),  // Broccoli
    (76, CLASS_ID_PLANT),  // Cabbage
    (92, CLASS_ID_PLANT),  // Carrot
    (146, CLASS_ID_PLANT), // Cucumber
    (213, CLASS_ID_PLANT), // Garden Asparagus
    (258, CLASS_ID_PLANT), // Houseplant
    (393, CLASS_ID_PLANT), // Plant
    (404, CLASS_ID_PLANT), // Potato
    (414, CLASS_ID_PLANT), // Radish
    (486, CLASS_ID_PLANT), // Squash (Plant)
    (566, CLASS_ID_PLANT), // Vegetable
    (600, CLASS_ID_PLANT), // Zucchini
    // 花卉 CLASS_ID_FLOWER (5)
    (126, CLASS_ID_FLOWER), // Common sunflower
    (195, CLASS_ID_FLOWER), // Flower
    (305, CLASS_ID_FLOWER), // Lavender (Plant)
    (311, CLASS_ID_FLOWER), // Lily
    (427, CLASS_ID_FLOWER), // Rose
    // 树木 CLASS_ID_TREE (4)
    (324, CLASS_ID_TREE), // Maple
    (364, CLASS_ID_TREE), // Palm tree
    (553, CLASS_ID_TREE), // Tree
    (586, CLASS_ID_TREE), // Willow
    // 果实 CLASS_ID_FRUIT (20)
    (10, CLASS_ID_FRUIT),  // Apple
    (21, CLASS_ID_FRUIT),  // Banana
    (89, CLASS_ID_FRUIT),  // Cantaloupe
    (119, CLASS_ID_FRUIT), // Coconut
    (125, CLASS_ID_FRUIT), // Common fig
    (210, CLASS_ID_FRUIT), // Fruit
    (226, CLASS_ID_FRUIT), // Grape
    (227, CLASS_ID_FRUIT), // Grapefruit
    (306, CLASS_ID_FRUIT), // Lemon
    (323, CLASS_ID_FRUIT), // Mango
    (356, CLASS_ID_FRUIT), // Orange
    (374, CLASS_ID_FRUIT), // Peach
    (375, CLASS_ID_FRUIT), // Pear
    (389, CLASS_ID_FRUIT), // Pineapple
    (399, CLASS_ID_FRUIT), // Pomegranate
    (409, CLASS_ID_FRUIT), // Pumpkin
    (496, CLASS_ID_FRUIT), // Strawberry
    (540, CLASS_ID_FRUIT), // Tomato
    (579, CLASS_ID_FRUIT), // Watermelon
    (592, CLASS_ID_FRUIT), // Winter melon
    // 真菌/蘑菇 CLASS_ID_MUSHROOM (1)
    (347, CLASS_ID_MUSHROOM), // Mushroom
];

/// OpenImages `IsGroupOf` 群体大框抑制参数：
/// 若一个框包含 ≥ 2 个互不重叠（`IoU < 0.20`）、未贴切片缝隙、且各自面积 `< 大框面积 × 0.45` 的
/// 同类独立子框（包含度 ≥ 0.70），则判定该大框为包住多个个体的群体框并剔除，保留各个独立个体框。
const GROUP_BOX_CHILD_MAX_RATIO: f32 = 0.45;
const GROUP_BOX_CHILD_CONTAINMENT_IOA: f32 = 0.70;
const GROUP_BOX_CHILD_MAX_PAIR_IOU: f32 = 0.20;

/// 近满幅候选的面积占比下限：这类框几乎总是背景（树冠/天空/整片植物），
/// 当图内还有更小的主体框时优先取后者。
const BACKGROUND_AREA_RATIO: f32 = 0.9;

/// 大幅生境背景（`tree`/`grass`/`plant`）面积下限：当它包住更小前景主体（如芦苇丛里的白鹭）时剔除。
const HABITAT_BACKDROP_MIN_AREA: f32 = 0.55;

/// 触发「仅有大幅背景框」切片救场的面积下限
const BACKDROP_ONLY_AREA_RATIO: f32 = 0.70;

/// 贴切片内部缝隙的判定边距（切片归一化坐标）
const SEAM_EDGE_EPS: f32 = 0.015;

/// 切片缝隙截断半框被完整框包含的最小交集占比（`inter / min(area_a, area_b)`）
const SEAM_CONTAINMENT_IOA: f32 = 0.70;

/// 同类局部小框（如鸟头）被高分完整框严格包含的最小交集占比
const STRICT_CONTAINMENT_IOA: f32 = 0.85;

/// 最终多主体上限：一张照片最多保留几个主体（在交叉验证 + 跨类去重之后截断）
pub(crate) const MAX_SUBJECTS: usize = 8;

/// 切片触发后的多主体放宽上限（本轮取 `max(configured_max, TILED_MAX_SUBJECTS)`）
pub(crate) const TILED_MAX_SUBJECTS: usize = 32;

/// 检测阶段宽松候选上限（未切片路径）：同类去重后保留给批量分类 + 交叉验证的候选上限，
/// 防止极端密集场景送出上百个框导致推理爆炸。
pub(crate) const MAX_CANDIDATES: usize = 24;

/// 切片检测阶段候选上限：切片后跨片收拢并做同类去重，保留更宽候选供后续交叉验证与跨类去重。
pub(crate) const TILED_MAX_CANDIDATES: usize = 64;

/// 默认切片重叠率（相邻切片重叠约占单片宽/高的 15%）。
pub const DEFAULT_TILE_OVERLAP: f32 = 0.15;

/// 0 框 / 纯背景框自动触发 2×2 切片救场的最小图边（小于 640px 切片只会放大模糊像素，直接跳过）
pub(crate) const TILE_RESCUE_MIN_SIDE: u32 = 640;

/// 自动触发切片的整图最少框数阈值
const TILE_TRIGGER_MIN_BOXES: usize = 4;
/// 自动触发切片的小框面积占比上限（相对全图面积）
const TILE_TRIGGER_SMALL_BOX_AREA: f32 = 0.02;
/// 自动触发切片的高清图长边阈值（与管线 `SOURCE_MAX_SIDE = 2048` 匹配，避免原 3000 死条件）
const TILE_TRIGGER_LARGE_IMAGE_SIDE: u32 = 1920;
/// 高清图多框触发切片所需的整图最少框数
const TILE_TRIGGER_LARGE_IMAGE_MIN_BOXES: usize = 2;
/// 高清图多框触发切片时，至少应存在面积小于该占比的中小主体（避免 2 只特写大鸟白切）
const TILE_TRIGGER_MEDIUM_BOX_AREA: f32 = 0.08;
/// 升级 3×3 切片网格的整图最少框数阈值
const TILE_UPGRADE_3X3_MIN_BOXES: usize = 6;

/// 群鸟切片检测模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TileDetectionMode {
    /// 自动：整图先跑一遍，满足多框/小框/大图条件时才切片
    #[default]
    Auto,
    /// 始终切片（整图 ≥ 6 框升 3×3，否则 2×2）
    Always,
    /// 关闭切片，仅跑整图检测
    Off,
}

/// 切片在源图上的像素矩形区域（保证 `x + w <= img_w`、`y + h <= img_h`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// 切片触发判定输入（纯数据，便于单测与调用方传参）。
#[derive(Debug, Clone, Copy)]
pub struct TileTriggerInput<'a> {
    pub img_w: u32,
    pub img_h: u32,
    pub full_dets: &'a [DetectionResult],
    pub mode: TileDetectionMode,
}

/// 去重 IoU 阈值：与已保留框重叠超过该值的候选视为同一主体。
/// 检测阶段仅做**同类**去重；跨类去重推迟到管线交叉验证之后，避免高分误检框把低分真框顶掉。
pub(crate) const DUP_IOU_THRESHOLD: f32 = 0.5;

/// 开放词表类别名（顺序即模型 `names` 元数据 0..18）
pub const CLASS_NAMES: [&str; 19] = [
    "animal", "bird", "mammal", "reptile", "amphibian", "fish", "insect", "spider",
    "crustacean", "mollusk", "worm", "plant", "flower", "tree", "leaf", "fruit", "grass",
    "mushroom", "lichen",
];

/// 检测结果
#[derive(Debug, Clone)]
pub struct DetectionResult {
    /// 归一化边界框 (0-1)
    pub bbox: BBox,
    /// 原始检测分数 (0-1，非百分制)
    pub raw_score: f32,
    /// 开放词表类别名（诊断用：能看出这段框是花还是鸟）
    pub class_name: &'static str,
}

/// 一个候选框（解析后的中间形态，纯数据便于单测与跨片聚合）
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) bbox: BBox,
    pub(crate) score: f32,
    pub(crate) class_id: usize,
    /// 该框是否贴到了切片的**内部**切割边（用于跨片去重时识别被切半的局部碎片）
    pub(crate) clipped_at_seam: bool,
}

/// 等比 LetterBox 变换参数（把 `src_w × src_h` 居中放进 `INPUT_SIZE × INPUT_SIZE` 灰底画布）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LetterBoxMeta {
    pub(crate) pad_x: f32,
    pub(crate) pad_y: f32,
    pub(crate) scaled_w: f32,
    pub(crate) scaled_h: f32,
}

impl LetterBoxMeta {
    /// 640×640 无填充恒等变换（供直接构造 640 像素坐标的单测使用）。
    #[cfg(test)]
    pub(crate) const fn identity() -> Self {
        Self {
            pad_x: 0.0,
            pad_y: 0.0,
            scaled_w: INPUT_SIZE as f32,
            scaled_h: INPUT_SIZE as f32,
        }
    }

    /// 计算给定宽高图的等比 LetterBox 缩放后尺寸与居中偏移。
    pub(crate) fn compute(src_w: u32, src_h: u32) -> (u32, u32, u32, u32, Self) {
        let w = src_w.max(1);
        let h = src_h.max(1);
        let scale = (INPUT_SIZE as f32 / w as f32).min(INPUT_SIZE as f32 / h as f32);
        let new_w = ((w as f32 * scale).round() as u32).clamp(1, INPUT_SIZE as u32);
        let new_h = ((h as f32 * scale).round() as u32).clamp(1, INPUT_SIZE as u32);
        let pad_x = (INPUT_SIZE as u32 - new_w) / 2;
        let pad_y = (INPUT_SIZE as u32 - new_h) / 2;
        let meta = Self {
            pad_x: pad_x as f32,
            pad_y: pad_y as f32,
            scaled_w: new_w as f32,
            scaled_h: new_h as f32,
        };
        (new_w, new_h, pad_x, pad_y, meta)
    }

    /// 把 640 像素空间框反算回源图 `[0, 1]` 归一化坐标；退化框返回 `None`。
    pub(crate) fn unmap_box(self, x1: f32, y1: f32, x2: f32, y2: f32) -> Option<BBox> {
        let nx1 = ((x1 - self.pad_x) / self.scaled_w).clamp(0.0, 1.0);
        let ny1 = ((y1 - self.pad_y) / self.scaled_h).clamp(0.0, 1.0);
        let nx2 = ((x2 - self.pad_x) / self.scaled_w).clamp(0.0, 1.0);
        let ny2 = ((y2 - self.pad_y) / self.scaled_h).clamp(0.0, 1.0);
        if nx2 <= nx1 || ny2 <= ny1 {
            None
        } else {
            Some(BBox::new(nx1, ny1, nx2, ny2))
        }
    }
}

/// 等比 LetterBox 640×640 + RGB/255 归一化 NCHW 张量（一次生成，`org_det` 与 `bird_det` 共享）。
pub(crate) fn prepare_letterbox_input(img: &DynamicImage) -> (Vec<f32>, LetterBoxMeta) {
    let (src_w, src_h) = img.dimensions();
    let (new_w, new_h, pad_x, pad_y, meta) = LetterBoxMeta::compute(src_w, src_h);
    let resized = if new_w == src_w && new_h == src_h {
        img.to_rgb8()
    } else {
        img.resize_exact(new_w, new_h, image::imageops::FilterType::Triangle)
            .to_rgb8()
    };

    let plane = INPUT_SIZE * INPUT_SIZE;
    let mut data = vec![LETTERBOX_PAD_VAL; 3 * plane];
    let raw = resized.as_raw();
    let nw = new_w as usize;
    let nh = new_h as usize;
    let px = pad_x as usize;
    let py = pad_y as usize;
    for y in 0..nh {
        let dst_row = (py + y) * INPUT_SIZE + px;
        let src_row = y * nw * 3;
        for x in 0..nw {
            let s = src_row + x * 3;
            let d = dst_row + x;
            data[d] = raw[s] as f32 / 255.0;
            data[plane + d] = raw[s + 1] as f32 / 255.0;
            data[2 * plane + d] = raw[s + 2] as f32 / 255.0;
        }
    }
    (data, meta)
}

/// 从源图裁出指定切片并生成 LetterBox NCHW 张量。
pub(crate) fn prepare_tile_letterbox_input(
    img: &DynamicImage,
    tile: TileRect,
) -> (Vec<f32>, LetterBoxMeta) {
    let cropped = img.crop_imm(tile.x, tile.y, tile.w, tile.h);
    prepare_letterbox_input(&cropped)
}

/// 生成 `grid_n × grid_n` 切片网格（行优先），覆盖整张 `img_w × img_h` 图像无漏边。
///
/// - 相邻切片重叠约 `overlap`（默认 [`DEFAULT_TILE_OVERLAP`] = 0.15，相对单片边长）；
/// - 兼容极小图：每片至少 1×1 且严格不越界；`img_w == 0 || img_h == 0` 返回空；
/// - `grid_n <= 1` 返回整图单片。
pub fn generate_tile_grid(img_w: u32, img_h: u32, grid_n: u32, overlap: f32) -> Vec<TileRect> {
    if img_w == 0 || img_h == 0 {
        return Vec::new();
    }
    if grid_n <= 1 {
        return vec![TileRect {
            x: 0,
            y: 0,
            w: img_w,
            h: img_h,
        }];
    }
    let xs = axis_tile_spans(img_w, grid_n, overlap);
    let ys = axis_tile_spans(img_h, grid_n, overlap);
    let mut tiles = Vec::with_capacity(xs.len() * ys.len());
    for &(y, h) in &ys {
        for &(x, w) in &xs {
            tiles.push(TileRect { x, y, w, h });
        }
    }
    tiles
}

/// 一维切片区间 `(start, len)`：保证覆盖 `[0, total)` 无间隙且 `start + len <= total`。
fn axis_tile_spans(total: u32, grid_n: u32, overlap: f32) -> Vec<(u32, u32)> {
    let r = if overlap.is_finite() {
        overlap.clamp(0.0, 0.45)
    } else {
        DEFAULT_TILE_OVERLAP
    };
    let denom = grid_n as f32 - (grid_n - 1) as f32 * r;
    let tile_len = ((total as f32 / denom).ceil() as u32).clamp(1, total);
    let span = total - tile_len;
    let mut out = Vec::with_capacity(grid_n as usize);
    for i in 0..grid_n {
        let start = if i + 1 == grid_n {
            span
        } else {
            (((i as f32) * (span as f32)) / ((grid_n - 1) as f32))
                .round()
                .clamp(0.0, span as f32) as u32
        };
        out.push((start, tile_len));
    }
    out
}

/// 根据整图检测结果决定是否触发切片检测与切片网格阶数（`None` / `Some(2)` / `Some(3)`）。
///
/// - `Off` → `None`；
/// - `Always` → `Some(if full_dets.len() >= 6 { 3 } else { 2 })`；
/// - `Auto` → 满足以下任一条件触发：
///   1. **0 框或仅有大幅背景框（面积 ≥ 70%）且源图长边 ≥ 640px**：触发 2×2 切片救场，避免密集群鸟/小鸟整图漏检直接退化整图识别；
///   2. `full_dets.len() >= 4`（≥ 6 升 3×3，否则 2×2）；
///   3. 存在小主体框（面积 `< 0.02`）；
///   4. 高清图（长边 ≥ 1920px）且 `full_dets.len() >= 2` 且存在中小主体（面积 `< 0.08`）。
///   普通单鸟/特写双鸟照不触发。
pub fn choose_tile_grid(
    img_w: u32,
    img_h: u32,
    full_dets: &[DetectionResult],
    mode: TileDetectionMode,
) -> Option<u32> {
    choose_tile_grid_for(TileTriggerInput {
        img_w,
        img_h,
        full_dets,
        mode,
    })
}

/// 是否为伴生植被背景类（`plant` / `tree` / `grass` / `leaf`），这类零碎枝叶/草丛不应单独触发群鸟切片。
fn is_foliage_clutter_class_name(class_name: &str) -> bool {
    matches!(class_name, "plant" | "tree" | "grass" | "leaf")
}

/// 是否为动物界粗类（画面中已有清晰动物主体时，只让小动物框触发小目标切片，避免鸟旁零星小果/花蕾白触发切片）。
fn is_animal_class_name(class_name: &str) -> bool {
    matches!(
        class_name,
        "animal"
            | "bird"
            | "mammal"
            | "reptile"
            | "amphibian"
            | "fish"
            | "insect"
            | "spider"
            | "crustacean"
            | "mollusk"
            | "worm"
    )
}

/// [`TileTriggerInput`] 形式的切片触发判定。
pub fn choose_tile_grid_for(input: TileTriggerInput<'_>) -> Option<u32> {
    let det_count = input.full_dets.len();
    let max_side = input.img_w.max(input.img_h);
    let grid_n = if det_count >= TILE_UPGRADE_3X3_MIN_BOXES {
        3
    } else {
        2
    };
    match input.mode {
        TileDetectionMode::Off => None,
        TileDetectionMode::Always => Some(grid_n),
        TileDetectionMode::Auto => {
            let only_backdrop_or_empty = input.full_dets.is_empty()
                || input
                    .full_dets
                    .iter()
                    .all(|d| bbox_area(d.bbox) >= BACKDROP_ONLY_AREA_RATIO);
            if only_backdrop_or_empty {
                return (max_side >= TILE_RESCUE_MIN_SIDE).then_some(2);
            }
            let has_animal = input.full_dets.iter().any(|d| is_animal_class_name(d.class_name));
            let is_trigger_subject = |d: &DetectionResult| {
                !is_foliage_clutter_class_name(d.class_name)
                    && (!has_animal || is_animal_class_name(d.class_name))
            };
            let has_small_box = input
                .full_dets
                .iter()
                .any(|d| is_trigger_subject(d) && bbox_area(d.bbox) < TILE_TRIGGER_SMALL_BOX_AREA);
            let large_img_multi = max_side >= TILE_TRIGGER_LARGE_IMAGE_SIDE
                && det_count >= TILE_TRIGGER_LARGE_IMAGE_MIN_BOXES
                && input
                    .full_dets
                    .iter()
                    .any(|d| is_trigger_subject(d) && bbox_area(d.bbox) < TILE_TRIGGER_MEDIUM_BOX_AREA);
            if det_count >= TILE_TRIGGER_MIN_BOXES || has_small_box || large_img_multi {
                Some(grid_n)
            } else {
                None
            }
        }
    }
}

/// 将切片内归一化坐标（0..1）映射回全图归一化坐标并 clamp 到 `[0, 1]`。
pub fn map_tile_bbox_to_full(
    tile_bbox: BBox,
    tile_rect: TileRect,
    img_w: u32,
    img_h: u32,
) -> BBox {
    if img_w == 0 || img_h == 0 || tile_rect.w == 0 || tile_rect.h == 0 {
        return BBox::new(0.0, 0.0, 0.0, 0.0);
    }
    let iw = img_w as f32;
    let ih = img_h as f32;
    let tx = tile_rect.x as f32;
    let ty = tile_rect.y as f32;
    let tw = tile_rect.w as f32;
    let th = tile_rect.h as f32;
    let x1 = ((tx + tile_bbox.x1 * tw) / iw).clamp(0.0, 1.0);
    let y1 = ((ty + tile_bbox.y1 * th) / ih).clamp(0.0, 1.0);
    let x2 = ((tx + tile_bbox.x2 * tw) / iw).clamp(0.0, 1.0);
    let y2 = ((ty + tile_bbox.y2 * th) / ih).clamp(0.0, 1.0);
    BBox::new(x1, y1, x2, y2)
}

/// 判断切片内框是否贴到了切片的**内部**切割缝隙（不含原图真正外边界）。
fn touches_inner_tile_seam(tile_bbox: BBox, tile_rect: TileRect, img_w: u32, img_h: u32) -> bool {
    (tile_rect.x > 0 && tile_bbox.x1 <= SEAM_EDGE_EPS)
        || (tile_rect.x + tile_rect.w < img_w && tile_bbox.x2 >= 1.0 - SEAM_EDGE_EPS)
        || (tile_rect.y > 0 && tile_bbox.y1 <= SEAM_EDGE_EPS)
        || (tile_rect.y + tile_rect.h < img_h && tile_bbox.y2 >= 1.0 - SEAM_EDGE_EPS)
}

/// 将切片坐标系下的一批原始候选映射回全图归一化坐标并标记贴缝状态（不做背景过滤与去重）。
pub(crate) fn map_candidates_to_full(
    candidates: Vec<Candidate>,
    tile_rect: TileRect,
    img_w: u32,
    img_h: u32,
) -> Vec<Candidate> {
    candidates
        .into_iter()
        .filter_map(|mut c| {
            let clipped = touches_inner_tile_seam(c.bbox, tile_rect, img_w, img_h);
            let mapped = map_tile_bbox_to_full(c.bbox, tile_rect, img_w, img_h);
            if mapped.x2 <= mapped.x1 || mapped.y2 <= mapped.y1 {
                return None;
            }
            c.bbox = mapped;
            c.clipped_at_seam = clipped;
            Some(c)
        })
        .collect()
}

/// 解析单个切片的 `org_det` 扁平输出并映射回全图归一化候选（供单测使用，恒等 LetterBox）。
#[cfg(test)]
pub(crate) fn parse_and_map_tile_candidates(
    flat: &[f32],
    tile_rect: TileRect,
    img_w: u32,
    img_h: u32,
) -> Vec<Candidate> {
    map_candidates_to_full(
        parse_org_det_candidates(flat, LetterBoxMeta::identity()),
        tile_rect,
        img_w,
        img_h,
    )
}

/// 使用共享 LetterBox NCHW 张量运行双模型检测（`org_det` + 可选 `bird_det`），返回融合原始候选。
///
/// 方便整图与各切片收集齐全部候选后，再按**相对全图面积**统一执行背景过滤与跨片/跨模型同类去重。
pub(crate) fn run_dual_detection_raw(
    org_session: &mut Session,
    bird_session: Option<&mut Session>,
    input_data: &[f32],
    meta: LetterBoxMeta,
) -> Result<Vec<Candidate>, RecognizeError> {
    let mut candidates = run_org_det_raw(org_session, input_data, meta)?;

    if let Some(bird_sess) = bird_session {
        match run_bird_det_raw(bird_sess, input_data, meta) {
            Ok(bird_cands) => candidates.extend(bird_cands),
            Err(e) => {
                tracing::warn!("[识别] bird_det 推理异常，本帧降级仅用 org_det: {e}");
            }
        }
    }
    Ok(candidates)
}

/// 对单个切片运行双模型检测并直接映射回全图归一化候选（标记贴缝状态，不做单片背景过滤与去重）。
///
/// 当 `org_session` 为 `None`（纯群鸟 3×3 快速路径）时仅跑 `bird_det`，省去 9 片重复 `org_det` 开销。
pub(crate) fn run_dual_detection_tile_raw(
    org_session: Option<&mut Session>,
    bird_session: Option<&mut Session>,
    input_data: &[f32],
    meta: LetterBoxMeta,
    tile_rect: TileRect,
    img_w: u32,
    img_h: u32,
) -> Result<Vec<Candidate>, RecognizeError> {
    let mut raw = Vec::new();
    if let Some(org_sess) = org_session {
        raw.extend(run_org_det_raw(org_sess, input_data, meta)?);
    }
    if let Some(bird_sess) = bird_session {
        match run_bird_det_raw(bird_sess, input_data, meta) {
            Ok(bird_cands) => raw.extend(bird_cands),
            Err(e) => {
                tracing::warn!("[识别] bird_det 切片推理异常，跳过本片 bird_det: {e}");
            }
        }
    }
    Ok(map_candidates_to_full(raw, tile_rect, img_w, img_h))
}

fn run_org_det_raw(
    session: &mut Session,
    input_data: &[f32],
    meta: LetterBoxMeta,
) -> Result<Vec<Candidate>, RecognizeError> {
    let tensor = TensorRef::from_array_view(([1usize, 3, INPUT_SIZE, INPUT_SIZE], input_data))?;
    let outputs = session.run(ort::inputs![tensor])?;
    // 模型异常防护：无输出时返回系统错误而非裸索引 panic
    let output = if outputs.len() == 0 {
        return Err(RecognizeError::ModelLoad("检测模型推理无输出".into()));
    } else {
        &outputs[0]
    };

    let (shape, flat) = output.try_extract_tensor::<f32>()?;
    if shape.len() == 3 && shape[0] == 1 && shape[1] >= OIV7_CHANNELS as i64 {
        let num_channels = shape[1] as usize;
        let num_anchors = shape[2] as usize;
        Ok(parse_oiv7_candidates(flat, num_channels, num_anchors, meta))
    } else if shape.len() == 3 && shape[0] == 1 && shape[2] == ROW_LEN as i64 {
        // 向下兼容旧版 YOLOE-26s-seg [1, 300, 38] 输出
        Ok(parse_org_det_candidates(flat, meta))
    } else {
        Err(RecognizeError::ModelLoad(format!(
            "org_det 输出形状异常（期望 YOLOv8s-OIV7 [1, 605, N] 或旧版 [1, N, 38]），实际 {shape:?}"
        )))
    }
}

fn run_bird_det_raw(
    session: &mut Session,
    input_data: &[f32],
    meta: LetterBoxMeta,
) -> Result<Vec<Candidate>, RecognizeError> {
    let tensor = TensorRef::from_array_view(([1usize, 3, INPUT_SIZE, INPUT_SIZE], input_data))?;
    let outputs = session.run(ort::inputs![tensor])?;
    if outputs.len() == 0 {
        return Err(RecognizeError::ModelLoad("bird_det 推理无输出".into()));
    }
    let (shape, flat) = outputs[0].try_extract_tensor::<f32>()?;
    if shape.len() != 3 || shape[0] != 1 {
        return Err(RecognizeError::ModelLoad(format!(
            "bird_det 输出形状异常（期望 [1, 84, N]），实际 {shape:?}"
        )));
    }
    let num_channels = shape[1] as usize;
    let num_anchors = shape[2] as usize;
    Ok(parse_bird_det_candidates(flat, num_channels, num_anchors, meta))
}

/// `org_det`（YOLOv8s-OIV7 `[1, 605, N]`）扁平输出 → 生物粗类候选列表（含层级收拢与单帧同类 NMS）。
///
/// - 仅按行扫描 [`OIV7_BIO_CLASS_MAP`] 中的 153 个生物通道（连续内存访问，单帧 <1ms）；
/// - 同 anchor 上多标签层级收拢：
///   1. 同一粗类取最高分（如 `Sparrow` + `Bird` → `bird`、`Rose` + `Flower` → `flower`）；
///   2. 植物界同 anchor 若同时命中 `flower`/`fruit` 与泛类 `plant`/`tree`，只留具体前景（`flower`/`fruit`），
///      避免同一朵花被拆成两框重复送入 BioCLIP；
///   3. 动物界同 anchor 若具体子类（如 `butterfly`/`squirrel`）分 ≥ `animal × 0.85`，剔除冗余泛类 `animal`；
/// - 单帧按粗类执行 `IoU >= 0.45` NMS，并清理与 `flower`/`fruit` 高度重叠（`IoU >= 0.65`）的泛类 `plant` 框。
pub(crate) fn parse_oiv7_candidates(
    flat: &[f32],
    num_channels: usize,
    num_anchors: usize,
    meta: LetterBoxMeta,
) -> Vec<Candidate> {
    if num_channels < OIV7_CHANNELS
        || num_anchors == 0
        || flat.len() < num_channels * num_anchors
    {
        return Vec::new();
    }

    // 1. 按通道行主序扫描 153 个生物通道，仅收集达标命中 (anchor_idx, coarse_id, score)
    let mut hits: Vec<(usize, usize, f32)> = Vec::new();
    for &(oiv7_cls, coarse_id) in OIV7_BIO_CLASS_MAP {
        let row_start = (4 + oiv7_cls) * num_anchors;
        let row = &flat[row_start..row_start + num_anchors];
        for (i, &score) in row.iter().enumerate() {
            if score.is_finite() && score >= SCORE_THRESHOLD {
                hits.push((i, coarse_id, score));
            }
        }
    }
    if hits.is_empty() {
        return Vec::new();
    }

    // 2. 按 anchor 聚合，做同粗类取 max + 同 anchor 植物/动物上下位收拢
    hits.sort_unstable_by_key(|&(anchor, coarse, _)| (anchor, coarse));
    let cx_row = &flat[0..num_anchors];
    let cy_row = &flat[num_anchors..2 * num_anchors];
    let w_row = &flat[2 * num_anchors..3 * num_anchors];
    let h_row = &flat[3 * num_anchors..4 * num_anchors];

    let mut raw: Vec<Candidate> = Vec::new();
    let mut start = 0usize;
    while start < hits.len() {
        let anchor = hits[start].0;
        let mut end = start + 1;
        while end < hits.len() && hits[end].0 == anchor {
            end += 1;
        }

        let cx = cx_row[anchor];
        let cy = cy_row[anchor];
        let bw = w_row[anchor];
        let bh = h_row[anchor];
        let maybe_bbox = if cx.is_finite() && cy.is_finite() && bw.is_finite() && bh.is_finite() {
            meta.unmap_box(cx - bw * 0.5, cy - bh * 0.5, cx + bw * 0.5, cy + bh * 0.5)
        } else {
            None
        };
        if let Some(bbox) = maybe_bbox {
            // 同 anchor 上合并相同 coarse_id（取最高分）
            let mut per_coarse = [0.0f32; CLASS_NAMES.len()];
            for &(_, coarse_id, score) in &hits[start..end] {
                if coarse_id < per_coarse.len() && score > per_coarse[coarse_id] {
                    per_coarse[coarse_id] = score;
                }
            }

            // 植物界同 anchor 收拢：flower / fruit / plant / tree 共享同一交叉验证规则（Plantae），
            // 优先留前景花/果，否则留 plant / tree 较高分者，避免同一朵花重复送分类。
            let best_specific_plant = [CLASS_ID_FLOWER, CLASS_ID_FRUIT]
                .into_iter()
                .filter(|&c| per_coarse[c] > 0.0)
                .max_by(|&a, &b| {
                    per_coarse[a]
                        .partial_cmp(&per_coarse[b])
                        .unwrap_or(Ordering::Equal)
                });
            if let Some(winner) = best_specific_plant {
                for c in [CLASS_ID_PLANT, CLASS_ID_FLOWER, CLASS_ID_TREE, CLASS_ID_FRUIT] {
                    if c != winner {
                        per_coarse[c] = 0.0;
                    }
                }
            } else if per_coarse[CLASS_ID_PLANT] > 0.0 && per_coarse[CLASS_ID_TREE] > 0.0 {
                if per_coarse[CLASS_ID_TREE] >= per_coarse[CLASS_ID_PLANT] {
                    per_coarse[CLASS_ID_PLANT] = 0.0;
                } else {
                    per_coarse[CLASS_ID_TREE] = 0.0;
                }
            }

            // 动物界同 anchor 收拢：具体子类置信度接近或高于泛类 `animal` 时，不重复发 `animal`
            let generic_animal = per_coarse[CLASS_ID_ANIMAL];
            if generic_animal > 0.0 {
                let max_specific_animal = (CLASS_ID_BIRD..=CLASS_ID_WORM)
                    .map(|c| per_coarse[c])
                    .fold(0.0f32, f32::max);
                if max_specific_animal >= generic_animal * 0.85 {
                    per_coarse[CLASS_ID_ANIMAL] = 0.0;
                }
            }

            for (class_id, &score) in per_coarse.iter().enumerate() {
                if score >= SCORE_THRESHOLD {
                    raw.push(Candidate {
                        bbox,
                        score,
                        class_id,
                        clipped_at_seam: false,
                    });
                }
            }
        }
        start = end;
    }

    // 3. 单帧同类 NMS（IoU >= 0.45）
    raw.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    let mut kept: Vec<Candidate> = Vec::new();
    for cand in raw {
        if kept
            .iter()
            .any(|k| k.class_id == cand.class_id && iou(&k.bbox, &cand.bbox) >= OIV7_NMS_IOU)
        {
            continue;
        }
        kept.push(cand);
    }

    // 4. 清理与花/果高度重叠（IoU >= 0.65）的泛类 plant 框，防止相邻 anchor 把同一朵花送分类两次
    let flower_or_fruit_boxes: Vec<BBox> = kept
        .iter()
        .filter(|c| matches!(c.class_id, CLASS_ID_FLOWER | CLASS_ID_FRUIT))
        .map(|c| c.bbox)
        .collect();
    if !flower_or_fruit_boxes.is_empty() {
        kept.retain(|c| {
            c.class_id != CLASS_ID_PLANT
                || !flower_or_fruit_boxes
                    .iter()
                    .any(|b| iou(b, &c.bbox) >= 0.65)
        });
    }

    kept
}

/// 旧版 `org_det`（YOLOE-26s-seg `[1, 300, 38]`）扁平输出 → 候选列表（纯函数，含 LetterBox 反算）。
///
/// 空槽位（conf 为 0）、低于阈值、退化为零面积/反向框的槽位全部丢弃。
pub(crate) fn parse_org_det_candidates(flat: &[f32], meta: LetterBoxMeta) -> Vec<Candidate> {
    let mut out = Vec::new();
    for row in flat.chunks_exact(ROW_LEN) {
        let score = row[4];
        if !score.is_finite() || score < SCORE_THRESHOLD {
            continue;
        }
        // 像素坐标 → 反算回源图归一化坐标；贴边越界值在 unmap_box 内统一夹紧
        let Some(bbox) = meta.unmap_box(row[0], row[1], row[2], row[3]) else {
            continue;
        };
        let class_id = row[5].max(0.0) as usize;
        out.push(Candidate {
            bbox,
            score,
            class_id,
            clipped_at_seam: false,
        });
    }
    out
}

/// `bird_det`（YOLO11s COCO `[1, 84, N]`）扁平输出 → 鸟/哺乳动物候选列表（含同类 NMS）。
///
/// 仅抽取 COCO `bird(14)` → `CLASS_ID_BIRD(1)` 与哺乳动物 `15..=23` → `CLASS_ID_MAMMAL(2)`，
/// 直接对齐 `org_det` 的 `CLASS_NAMES` 编号，使双模型重叠框在送入 BioCLIP 前就能一次去重。
pub(crate) fn parse_bird_det_candidates(
    flat: &[f32],
    num_channels: usize,
    num_anchors: usize,
    meta: LetterBoxMeta,
) -> Vec<Candidate> {
    if num_channels < COCO_MIN_CHANNELS
        || num_anchors == 0
        || flat.len() < num_channels * num_anchors
    {
        return Vec::new();
    }
    let cx_row = &flat[0..num_anchors];
    let cy_row = &flat[num_anchors..2 * num_anchors];
    let w_row = &flat[2 * num_anchors..3 * num_anchors];
    let h_row = &flat[3 * num_anchors..4 * num_anchors];
    let bird_row = &flat[(4 + COCO_BIRD_CLASS) * num_anchors..(5 + COCO_BIRD_CLASS) * num_anchors];

    let mut raw = Vec::new();
    for i in 0..num_anchors {
        let bird_score = bird_row[i];
        let mut mammal_score = 0.0f32;
        for c in COCO_MAMMAL_CLASSES {
            let s = flat[(4 + c) * num_anchors + i];
            if s > mammal_score {
                mammal_score = s;
            }
        }
        let has_bird = bird_score.is_finite() && bird_score >= BIRD_DET_SCORE_THRESHOLD;
        let has_mammal = mammal_score.is_finite() && mammal_score >= BIRD_DET_SCORE_THRESHOLD;
        if !has_bird && !has_mammal {
            continue;
        }
        let cx = cx_row[i];
        let cy = cy_row[i];
        let bw = w_row[i];
        let bh = h_row[i];
        if !cx.is_finite() || !cy.is_finite() || !bw.is_finite() || !bh.is_finite() {
            continue;
        }
        let Some(bbox) = meta.unmap_box(cx - bw * 0.5, cy - bh * 0.5, cx + bw * 0.5, cy + bh * 0.5)
        else {
            continue;
        };
        if has_bird {
            raw.push(Candidate {
                bbox,
                score: bird_score,
                class_id: CLASS_ID_BIRD,
                clipped_at_seam: false,
            });
        }
        if has_mammal {
            raw.push(Candidate {
                bbox,
                score: mammal_score,
                class_id: CLASS_ID_MAMMAL,
                clipped_at_seam: false,
            });
        }
    }

    // 单帧同类 NMS（IoU >= 0.45）
    raw.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    let mut kept: Vec<Candidate> = Vec::new();
    for cand in raw {
        if kept
            .iter()
            .any(|k| k.class_id == cand.class_id && iou(&k.bbox, &cand.bbox) >= BIRD_DET_NMS_IOU)
        {
            continue;
        }
        kept.push(cand);
    }
    kept
}

/// 是否为容易把整幅生境框进去的大面积植被背景类（`plant` / `tree` / `grass`）。
fn is_habitat_backdrop_class(class_id: usize) -> bool {
    matches!(CLASS_NAMES.get(class_id).copied(), Some("plant" | "tree" | "grass"))
}

/// 判断 `c` 是否为 OpenImages `IsGroupOf` 群体大框（包住 ≥ 2 个未贴缝、互不重叠的更小同类独立个体框）。
///
/// 仅计入 `!other.clipped_at_seam` 的完整个体框，避免跨切片缝隙的一只大鸟被左右两半截断框误判成群体框。
fn is_group_box_wrapping_individuals(c: &Candidate, non_full: &[&Candidate]) -> bool {
    let area_c = bbox_area(c.bbox);
    if area_c <= 0.0 {
        return false;
    }
    let children: Vec<&Candidate> = non_full
        .iter()
        .copied()
        .filter(|other| {
            if std::ptr::eq(*other, c) || other.clipped_at_seam {
                return false;
            }
            let class_matches = other.class_id == c.class_id
                || (c.class_id == CLASS_ID_ANIMAL
                    && (CLASS_ID_BIRD..=CLASS_ID_WORM).contains(&other.class_id));
            if !class_matches {
                return false;
            }
            let area_o = bbox_area(other.bbox);
            area_o > 0.0
                && area_o < area_c * GROUP_BOX_CHILD_MAX_RATIO
                && ioa_smaller(&c.bbox, &other.bbox) >= GROUP_BOX_CHILD_CONTAINMENT_IOA
        })
        .collect();
    if children.len() < 2 {
        return false;
    }
    for i in 0..children.len() {
        for j in (i + 1)..children.len() {
            if iou(&children[i].bbox, &children[j].bbox) < GROUP_BOX_CHILD_MAX_PAIR_IOU {
                return true;
            }
        }
    }
    false
}

/// 候选 → 检测阶段候选列表（纯函数，默认宽松上限 [`MAX_CANDIDATES`] = 24）。
#[cfg(test)]
pub(crate) fn pick_subjects(candidates: &[Candidate]) -> Vec<DetectionResult> {
    pick_subjects_with_limit(candidates, MAX_CANDIDATES)
}

/// 候选 → 检测阶段候选列表（纯函数，支持指定候选上限，例如切片路径 [`TILED_MAX_CANDIDATES`]）。
///
/// 规则：
/// 1. 剔除近满幅背景框（相对**全图**面积 ≥ 0.90）、包住更小前景主体的生境大背景框
///    （`tree`/`grass`/`plant` 面积 ≥ 0.55 且包含任一面积 < 0.40 的主体 ≥ 70%），
///    以及包住 ≥ 2 个独立个体框的 OpenImages `IsGroupOf` 群体大框；
///    只有背景时退化保留背景框。
/// 2. 按**先未贴切片缝隙完整框、后贴缝半框**（各自按置信度降序）贪心选取，做同类去重：
///    - 常规 IoU ≥ 0.50；
///    - 贴切片内缝的半框被更大同类框包含 ≥ 70%；
///    - 局部小框（面积 < 65%）被更高分同类框严格包含 ≥ 85%。
/// 3. 最终按置信度降序重排并截断到 `max_candidates`；最终主体截断由管线在交叉验证与跨类去重后完成。
pub(crate) fn pick_subjects_with_limit(
    candidates: &[Candidate],
    max_candidates: usize,
) -> Vec<DetectionResult> {
    if max_candidates == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let to_result = |c: &Candidate| DetectionResult {
        bbox: c.bbox,
        raw_score: c.score,
        class_name: CLASS_NAMES.get(c.class_id).copied().unwrap_or("unknown"),
    };
    let non_full: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| bbox_area(c.bbox) < BACKGROUND_AREA_RATIO)
        .collect();
    let subjects: Vec<&Candidate> = non_full
        .iter()
        .copied()
        .filter(|c| {
            let area_c = bbox_area(c.bbox);
            if is_habitat_backdrop_class(c.class_id)
                && area_c >= HABITAT_BACKDROP_MIN_AREA
                && non_full.iter().any(|other| {
                    let area_o = bbox_area(other.bbox);
                    area_o < 0.40
                        && area_o < area_c * 0.5
                        && ioa_smaller(&c.bbox, &other.bbox) >= 0.70
                })
            {
                // 大幅树冠/草地包住了更小的前景主体（例如芦苇丛里的白鹭）→ 当生境背景剔除
                return false;
            }
            if is_group_box_wrapping_individuals(c, &non_full) {
                // OpenImages IsGroupOf 群体框包住 ≥ 2 个独立个体 → 剔除群体框、保留个体
                return false;
            }
            true
        })
        .collect();
    let mut pool = if !subjects.is_empty() {
        subjects
    } else if !non_full.is_empty() {
        non_full
    } else {
        candidates.iter().collect::<Vec<_>>()
    };
    // 去重顺序：**先完整未贴缝框、后贴切片内缝半框**，各自按置信度降序。
    // 这样当一只鸟跨在切片缝上时，即使某半片的半身框局部打分略高于完整框，
    // 也不会把完整框先顶掉从而导致左右两半片各自保留成两个重复主体。
    pool.sort_by(|a, b| {
        a.clipped_at_seam
            .cmp(&b.clipped_at_seam)
            .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal))
    });

    let mut kept: Vec<&Candidate> = Vec::new();
    for c in pool {
        let area_c = bbox_area(c.bbox);
        let is_dup = kept.iter().any(|k| {
            if k.class_id != c.class_id {
                return false;
            }
            if iou(&k.bbox, &c.bbox) >= DUP_IOU_THRESHOLD {
                return true;
            }
            let area_k = bbox_area(k.bbox);
            if c.clipped_at_seam
                && area_c < area_k
                && ioa_smaller(&k.bbox, &c.bbox) >= SEAM_CONTAINMENT_IOA
            {
                return true;
            }
            area_c < area_k * 0.65 && ioa_smaller(&k.bbox, &c.bbox) >= STRICT_CONTAINMENT_IOA
        });
        if is_dup {
            continue;
        }
        kept.push(c);
    }

    // 最终仍按置信度降序排列并截断（保证主主体 = 最高置信度主体）
    kept.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.clipped_at_seam.cmp(&b.clipped_at_seam))
    });
    kept.truncate(max_candidates);
    kept.into_iter().map(to_result).collect()
}

/// 交叉验证（docs/todo.md #16，规则搬自 bioclip_demo/src/detect.rs）：
/// 检测器声称的**粗类群**与 BioCLIP 认出的**细类群**是否自洽。
///
/// 不自洽说明这个框是误检——例如花朵被误检成鸟，裁出来 BioCLIP 说是植物。
/// 检测器只是我们的前处理，拿不准的框宁可丢掉：丢掉后会退回整图识别，
/// 不会把整张图的结果一起丢（见 pipeline 的兜底）。
///
/// ranks 是七级分类 [界, 门, 纲, 目, 科, 属, 种]，空串 = 该级缺。
/// **认不出的粗类名一律放行**（不拿不确定当证据丢框）。
/// 与 bioclip_demo 的一处**有意差别**：那边标签路径永远来自标签空间，而本仓的
/// 名录兜底路径会产出空 ranks（catalog.rs 的 TaxonMatch.ranks = vec![]）。
/// 没有分类证据时一律放行——否则凡是走名录兜底的主体都会被误判成误检丢掉。
pub fn class_is_consistent(det_class: &str, ranks: &[String]) -> bool {
    if ranks.iter().all(|s| s.is_empty()) {
        return true;
    }
    let get = |i: usize| ranks.get(i).map_or("", String::as_str);
    let (kingdom, phylum, class) = (get(0), get(1), get(2));
    match det_class {
        "animal" => kingdom == "Animalia",
        "bird" => class == "Aves",
        "mammal" => class == "Mammalia",
        "reptile" => matches!(
            class,
            "Reptilia" | "Squamata" | "Testudines" | "Crocodylia" | "Rhynchocephalia"
        ),
        "amphibian" => class == "Amphibia",
        "fish" => matches!(
            class,
            "Actinopterygii"
                | "Chondrichthyes"
                | "Sarcopterygii"
                | "Myxini"
                | "Petromyzontida"
                | "Cephalaspidomorphi"
        ),
        "insect" => class == "Insecta",
        "spider" => class == "Arachnida",
        "crustacean" => matches!(
            class,
            "Malacostraca" | "Branchiopoda" | "Maxillopoda" | "Ostracoda" | "Remipedia"
        ),
        "mollusk" => phylum == "Mollusca",
        // 环节/扁形/线虫分散在好几个门，没法用一条规则收；认不出具体门时放行
        "worm" => matches!(
            phylum,
            "" | "Annelida" | "Platyhelminthes" | "Nematoda" | "Sipuncula" | "Echiura"
        ),
        "plant" | "flower" | "tree" | "leaf" | "fruit" | "grass" => {
            matches!(kingdom, "Plantae" | "Archaeplastida")
        }
        // 地衣是真菌与藻类的共生体，名录里归在真菌界
        "mushroom" | "lichen" => kingdom == "Fungi",
        _ => true,
    }
}

/// 单个归一化框的面积（0..1）。
#[inline]
pub(crate) fn bbox_area(b: BBox) -> f32 {
    (b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0)
}

/// 两个归一化框的交集面积。
#[inline]
fn bbox_intersection(a: &BBox, b: &BBox) -> f32 {
    let ix = (a.x2.min(b.x2) - a.x1.max(b.x1)).max(0.0);
    let iy = (a.y2.min(b.y2) - a.y1.max(b.y1)).max(0.0);
    ix * iy
}

/// 两个归一化框的 IoU（0..1）。
pub(crate) fn iou(a: &BBox, b: &BBox) -> f32 {
    let inter = bbox_intersection(a, b);
    let area_a = bbox_area(*a);
    let area_b = bbox_area(*b);
    inter / (area_a + area_b - inter).max(f32::MIN_POSITIVE)
}

/// 交集占较小框面积的比例（IoMin / 包含度，0..1），用于识别被大框包住的切片半框或局部碎片。
pub(crate) fn ioa_smaller(a: &BBox, b: &BBox) -> f32 {
    let inter = bbox_intersection(a, b);
    let min_area = bbox_area(*a).min(bbox_area(*b));
    inter / min_area.max(f32::MIN_POSITIVE)
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    /// 造一行 38 通道：[x1,y1,x2,y2, conf, cls, 32×系数]
    fn row(x1: f32, y1: f32, x2: f32, y2: f32, conf: f32, cls: f32) -> Vec<f32> {
        let mut r = vec![x1, y1, x2, y2, conf, cls];
        r.extend(std::iter::repeat(0.0).take(32));
        r
    }

    fn ranks(kingdom: &str, phylum: &str, class: &str) -> Vec<String> {
        [kingdom, phylum, class, "", "", "", ""]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn test_class_is_consistent_accepts_matching_kinds() {
        let bird = ranks("Animalia", "Chordata", "Aves");
        assert!(class_is_consistent("bird", &bird));
        assert!(class_is_consistent("animal", &bird));
        let plant = ranks("Plantae", "Tracheophyta", "Magnoliopsida");
        assert!(class_is_consistent("flower", &plant));
        assert!(class_is_consistent("tree", &plant));
        let mushroom = ranks("Fungi", "Basidiomycota", "Agaricomycetes");
        assert!(class_is_consistent("mushroom", &mushroom));
        assert!(class_is_consistent("lichen", &mushroom));
    }

    #[test]
    fn test_class_is_consistent_rejects_mismatched_kinds() {
        // 花朵被误检成鸟：检测器说 bird、分类器说是植物 → 误检，丢掉
        let plant = ranks("Plantae", "Tracheophyta", "Magnoliopsida");
        assert!(!class_is_consistent("bird", &plant));
        assert!(!class_is_consistent("mammal", &plant));
        // 反过来同样成立：鸟被误检成花
        let bird = ranks("Animalia", "Chordata", "Aves");
        assert!(!class_is_consistent("flower", &bird));
        assert!(!class_is_consistent("insect", &bird));
    }

    #[test]
    fn test_class_is_consistent_passes_unknown_and_missing_ranks() {
        // 防御：认不出的粗类名、空 ranks 都不该被当成「不自洽」丢框
        assert!(class_is_consistent("unknown", &ranks("Plantae", "", "")));
        assert!(class_is_consistent("worm", &ranks("", "", "")));
        assert!(class_is_consistent("animal", &[]));
        assert!(class_is_consistent("bird", &[]));
    }

    fn cand(bbox: BBox, score: f32, class_id: usize) -> Candidate {
        Candidate {
            bbox,
            score,
            class_id,
            clipped_at_seam: false,
        }
    }

    #[test]
    fn test_parse_skips_padding_low_score_and_invalid_box() {
        let mut flat = Vec::new();
        flat.extend(row(10.0, 20.0, 300.0, 400.0, 0.9, 1.0)); // 有效
        flat.extend(row(0.0, 0.0, 0.0, 0.0, 0.0, 0.0)); // 空槽位（全 0）
        flat.extend(row(50.0, 60.0, 100.0, 200.0, 0.1, 2.0)); // 低于阈值
        flat.extend(row(300.0, 20.0, 10.0, 400.0, 0.8, 3.0)); // x2 < x1
        let c = parse_org_det_candidates(&flat, LetterBoxMeta::identity());
        assert_eq!(c.len(), 1);
        assert!((c[0].bbox.x1 - 10.0 / 640.0).abs() < 1e-6);
        assert!((c[0].bbox.y2 - 400.0 / 640.0).abs() < 1e-6);
        assert_eq!(c[0].class_id, 1);
        assert!((c[0].score - 0.9).abs() < 1e-6);
    }

    #[test]
    fn test_parse_clamps_out_of_range_pixels() {
        // 贴边检测会出现负坐标/超出 640 的坐标（实测 -5.25 / 640.64）
        let flat = row(-5.25, -0.01, 640.64, 637.44, 0.5, 13.0);
        let c = parse_org_det_candidates(&flat, LetterBoxMeta::identity());
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].bbox.x1, 0.0);
        assert_eq!(c[0].bbox.x2, 1.0);
        assert_eq!(c[0].bbox.y2, 637.44 / 640.0);
    }

    #[test]
    fn test_parse_short_output_is_empty() {
        assert!(parse_org_det_candidates(&[], LetterBoxMeta::identity()).is_empty());
        assert!(parse_org_det_candidates(&[1.0, 2.0, 3.0], LetterBoxMeta::identity()).is_empty());
    }

    #[test]
    fn test_letterbox_compute_and_unmap_roundtrip() {
        // 横图 1200×800（3:2）：缩到 640×427，上下各垫 ~106px
        let (nw, nh, px, py, meta) = LetterBoxMeta::compute(1200, 800);
        assert_eq!(nw, 640);
        assert_eq!(nh, 427);
        assert_eq!(px, 0);
        assert_eq!(py, 106);
        // 满幅图对应 LetterBox 内有效区 → 反算回 [0, 0, 1, 1]
        let full = meta
            .unmap_box(px as f32, py as f32, (px + nw) as f32, (py + nh) as f32)
            .unwrap();
        assert!((full.x1 - 0.0).abs() < 1e-6);
        assert!((full.y1 - 0.0).abs() < 1e-6);
        assert!((full.x2 - 1.0).abs() < 1e-6);
        assert!((full.y2 - 1.0).abs() < 1e-6);
        // 仅落在上方灰边里的假框应退化并丢弃
        assert!(meta.unmap_box(10.0, 0.0, 100.0, 50.0).is_none());

        // 竖图 400×800（1:2）：缩到 320×640，左右各垫 160px
        let (nw, nh, px, py, meta) = LetterBoxMeta::compute(400, 800);
        assert_eq!((nw, nh, px, py), (320, 640, 160, 0));
        // 原图水平中心 [0.25, 0.75] 对应 LetterBox x ∈ [240, 400]
        let mid = meta.unmap_box(240.0, 160.0, 400.0, 480.0).unwrap();
        assert!((mid.x1 - 0.25).abs() < 1e-6);
        assert!((mid.x2 - 0.75).abs() < 1e-6);
        assert!((mid.y1 - 0.25).abs() < 1e-6);
        assert!((mid.y2 - 0.75).abs() < 1e-6);
    }

    #[test]
    fn test_prepare_letterbox_input_fills_114_padding_and_centered_pixels() {
        // 200×100 纯白图 → LetterBox 后宽 640、高 320，y∈[0,160) 与 y∈[480,640) 应为 114/255
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            200,
            100,
            image::Rgb([255, 0, 128]),
        ));
        let (buf, meta) = prepare_letterbox_input(&img);
        assert_eq!(buf.len(), 3 * INPUT_SIZE * INPUT_SIZE);
        assert_eq!((meta.pad_x, meta.pad_y, meta.scaled_w, meta.scaled_h), (0.0, 160.0, 640.0, 320.0));
        let plane = INPUT_SIZE * INPUT_SIZE;
        // 顶边灰带 (y=10, x=10)
        let pad_idx = 10 * INPUT_SIZE + 10;
        assert!((buf[pad_idx] - LETTERBOX_PAD_VAL).abs() < 1e-6);
        assert!((buf[plane + pad_idx] - LETTERBOX_PAD_VAL).abs() < 1e-6);
        assert!((buf[2 * plane + pad_idx] - LETTERBOX_PAD_VAL).abs() < 1e-6);
        // 居中有效区 (y=320, x=320)
        let mid_idx = 320 * INPUT_SIZE + 320;
        assert!((buf[mid_idx] - 1.0).abs() < 1e-4);
        assert!((buf[plane + mid_idx] - 0.0).abs() < 1e-4);
        assert!((buf[2 * plane + mid_idx] - 128.0 / 255.0).abs() < 1e-2);
    }

    #[test]
    fn test_parse_bird_det_candidates_filters_coco_classes_and_applies_nms() {
        // 构造 [1, 84, 4] 四个 anchor：
        // anchor 0: COCO bird(14) 0.90，位置 [100..200, 100..200]
        // anchor 1: COCO bird(14) 0.70，与 anchor 0 高度重叠 → 应被 NMS 去重
        // anchor 2: COCO person(0) 0.99 → 非鸟/哺乳动物，应跳过
        // anchor 3: COCO dog(16) 0.80，位置 [400..500, 400..500] → 映射到 mammal(2)
        let n = 4usize;
        let ch = 84usize;
        let mut flat = vec![0.0f32; ch * n];
        let set_anchor = |flat: &mut [f32], idx: usize, cx: f32, cy: f32, w: f32, h: f32, coco_cls: usize, score: f32| {
            flat[idx] = cx;
            flat[n + idx] = cy;
            flat[2 * n + idx] = w;
            flat[3 * n + idx] = h;
            flat[(4 + coco_cls) * n + idx] = score;
        };
        set_anchor(&mut flat, 0, 150.0, 150.0, 100.0, 100.0, COCO_BIRD_CLASS, 0.90);
        set_anchor(&mut flat, 1, 155.0, 155.0, 100.0, 100.0, COCO_BIRD_CLASS, 0.70);
        set_anchor(&mut flat, 2, 300.0, 300.0, 120.0, 200.0, 0, 0.99); // person
        set_anchor(&mut flat, 3, 450.0, 450.0, 100.0, 100.0, 16, 0.80); // dog -> mammal

        let out = parse_bird_det_candidates(&flat, ch, n, LetterBoxMeta::identity());
        assert_eq!(out.len(), 2, "person 应被忽略，重叠鸟框应被 NMS 合并");
        assert_eq!(out[0].class_id, CLASS_ID_BIRD);
        assert!((out[0].score - 0.90).abs() < 1e-6);
        assert_eq!(out[1].class_id, CLASS_ID_MAMMAL);
        assert!((out[1].score - 0.80).abs() < 1e-6);
    }

    #[test]
    fn test_oiv7_bio_class_map_integrity() {
        assert_eq!(OIV7_BIO_CLASS_MAP.len(), 153);
        let mut seen = std::collections::HashSet::new();
        for &(oiv7_id, coarse_id) in OIV7_BIO_CLASS_MAP {
            assert!(
                oiv7_id < OIV7_NUM_CLASSES,
                "OIV7 类别号 {oiv7_id} 超出 0..601"
            );
            assert!(
                coarse_id < CLASS_NAMES.len(),
                "粗类号 {coarse_id} 超出 CLASS_NAMES"
            );
            assert!(seen.insert(oiv7_id), "OIV7 类别号 {oiv7_id} 重复出现");
        }
        // 确认非生物高频干扰类未混入白名单
        for non_bio in [90usize /* Car */, 381 /* Person */, 112 /* Christmas tree */, 158 /* Dinosaur */, 525 /* Teddy bear */] {
            assert!(!seen.contains(&non_bio), "非生物类 {non_bio} 不应在白名单中");
        }
    }

    #[test]
    fn test_parse_oiv7_candidates_filters_non_bio_collapses_hierarchy_and_applies_nms() {
        // 构造 [1, 605, 6] 六个 anchor：
        // 0: Sparrow(479)=0.78 + Bird(49)=0.60 + Animal(7)=0.50 → 收拢成单条 bird(0.78)
        // 1: Bird(49)=0.65，与 anchor 0 高度重叠 → 被同类 NMS 合并
        // 2: Person(381)=0.99 → 非生物，忽略
        // 3: Rose(427)=0.82 + Flower(195)=0.70 + Plant(393)=0.55 → 收拢成单条 flower(0.82)
        // 4: Plant(393)=0.60，紧邻 anchor 3（IoU >= 0.65）→ 被花/果优先规则清理
        // 5: Squirrel(488)=0.65 + Butterfly(75)=0.0 → 保留 mammal(0.65)
        let n = 6usize;
        let ch = OIV7_CHANNELS;
        let mut flat = vec![0.0f32; ch * n];
        let set_box = |flat: &mut [f32], idx: usize, cx: f32, cy: f32, w: f32, h: f32| {
            flat[idx] = cx;
            flat[n + idx] = cy;
            flat[2 * n + idx] = w;
            flat[3 * n + idx] = h;
        };
        let set_cls = |flat: &mut [f32], idx: usize, oiv7_cls: usize, score: f32| {
            flat[(4 + oiv7_cls) * n + idx] = score;
        };

        set_box(&mut flat, 0, 120.0, 120.0, 80.0, 80.0);
        set_cls(&mut flat, 0, 479, 0.78); // Sparrow
        set_cls(&mut flat, 0, 49, 0.60); // Bird
        set_cls(&mut flat, 0, 7, 0.50); // Animal

        set_box(&mut flat, 1, 124.0, 122.0, 80.0, 80.0);
        set_cls(&mut flat, 1, 49, 0.65); // Bird (dup)

        set_box(&mut flat, 2, 320.0, 320.0, 160.0, 260.0);
        set_cls(&mut flat, 2, 381, 0.99); // Person (non-bio)

        set_box(&mut flat, 3, 480.0, 140.0, 100.0, 100.0);
        set_cls(&mut flat, 3, 427, 0.82); // Rose
        set_cls(&mut flat, 3, 195, 0.70); // Flower
        set_cls(&mut flat, 3, 393, 0.55); // Plant

        set_box(&mut flat, 4, 482.0, 142.0, 102.0, 100.0);
        set_cls(&mut flat, 4, 393, 0.60); // Plant overlapping Rose

        set_box(&mut flat, 5, 500.0, 500.0, 90.0, 90.0);
        set_cls(&mut flat, 5, 488, 0.65); // Squirrel

        let out = parse_oiv7_candidates(&flat, ch, n, LetterBoxMeta::identity());
        assert_eq!(out.len(), 3, "应只剩 flower / bird / mammal 各 1 框，实际: {out:?}");
        assert_eq!(out[0].class_id, CLASS_ID_FLOWER);
        assert!((out[0].score - 0.82).abs() < 1e-6);
        assert_eq!(out[1].class_id, CLASS_ID_BIRD);
        assert!((out[1].score - 0.78).abs() < 1e-6);
        assert_eq!(out[2].class_id, CLASS_ID_MAMMAL);
        assert!((out[2].score - 0.65).abs() < 1e-6);
    }

    #[test]
    fn test_pick_subjects_drops_oiv7_group_box_wrapping_multiple_birds() {
        // OpenImages IsGroupOf 群体框包住 3 只互不重叠的独立麻雀（即使群体框分高于部分单鸟），
        // 应剔除群体大框、保留全部 3 只独立麻雀。
        let group = cand(BBox::new(0.10, 0.20, 0.70, 0.60), 0.55, CLASS_ID_BIRD);
        let b1 = cand(BBox::new(0.12, 0.25, 0.22, 0.35), 0.80, CLASS_ID_BIRD);
        let b2 = cand(BBox::new(0.32, 0.30, 0.42, 0.42), 0.40, CLASS_ID_BIRD);
        let b3 = cand(BBox::new(0.55, 0.35, 0.66, 0.48), 0.35, CLASS_ID_BIRD);
        let out = pick_subjects(&[group, b1, b2, b3]);
        assert_eq!(out.len(), 3, "群体大框应被剔除，3 只独立麻雀应全部保留");
        assert!(out.iter().all(|d| bbox_area(d.bbox) < 0.05));

        // 反向验证：单只大鸟 + 1 个内部局部小框（如鸟头）不应触发群体框抑制，应保留整鸟
        let single_bird = cand(BBox::new(0.20, 0.20, 0.60, 0.70), 0.85, CLASS_ID_BIRD);
        let single_head = cand(BBox::new(0.25, 0.22, 0.38, 0.36), 0.50, CLASS_ID_BIRD);
        let out_single = pick_subjects(&[single_bird, single_head]);
        assert_eq!(out_single.len(), 1, "单只鸟加一个局部框应合并保留整鸟");
        assert!((out_single[0].raw_score - 0.85).abs() < 1e-6);
    }

    #[test]
    fn test_pick_subjects_drops_full_frame_background() {
        // 实测场景：鸟 0.681（小框）vs 整幅树 0.617 → 只留鸟
        let cands = vec![
            cand(BBox::new(0.307, 0.377, 0.606, 0.886), 0.681, 1),
            cand(BBox::new(0.0, 0.001, 0.994, 1.0), 0.617, 13),
        ];
        let out = pick_subjects(&cands);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].class_name, "bird");
        assert!((out[0].raw_score - 0.681).abs() < 1e-6);
    }

    #[test]
    fn test_pick_subjects_drops_habitat_backdrop_containing_bird() {
        // 实测场景（白鹭）：草丛 grass 0.571 占画幅 75%（<0.9）且包住白鹭 bird 0.454 → 剔除生境背景草丛
        let cands = vec![
            cand(BBox::new(0.0, 0.0, 1.0, 0.75), 0.571, 16), // grass
            cand(BBox::new(0.42, 0.16, 0.57, 0.29), 0.454, 1), // bird
        ];
        let out = pick_subjects(&cands);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].class_name, "bird");

        // 纯风景/纯树照（无包住的小主体）：大幅 tree 应保留
        let pure_tree = vec![cand(BBox::new(0.0, 0.0, 1.0, 0.75), 0.60, 13)];
        let out_tree = pick_subjects(&pure_tree);
        assert_eq!(out_tree.len(), 1);
        assert_eq!(out_tree[0].class_name, "tree");
    }

    #[test]
    fn test_pick_subjects_keeps_full_frame_when_only_candidate() {
        // 只有整幅背景框时仍返回它（等价整图识别，好过什么都不给）
        let cands = vec![cand(BBox::new(0.005, 0.002, 0.999, 0.998), 0.273, 13)];
        let out = pick_subjects(&cands);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].class_name, "tree");
    }

    #[test]
    fn test_pick_subjects_multi_sorted_by_score() {
        // 多个主体框：按置信度降序返回
        let cands = vec![
            cand(BBox::new(0.1, 0.1, 0.3, 0.3), 0.5, 1),
            cand(BBox::new(0.6, 0.6, 0.9, 0.9), 0.7, 12),
            cand(BBox::new(0.05, 0.6, 0.2, 0.85), 0.4, 6),
        ];
        let out = pick_subjects(&cands);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].class_name, "flower");
        assert_eq!(out[1].class_name, "bird");
        assert_eq!(out[2].class_name, "insect");
    }

    #[test]
    fn test_pick_subjects_dedup_same_class_only() {
        // 同类高度重叠的两个框 → 去重只留高分者
        let same_class = vec![
            cand(BBox::new(0.1, 0.1, 0.4, 0.4), 0.9, 1),
            cand(BBox::new(0.12, 0.12, 0.42, 0.42), 0.8, 1),
        ];
        let out = pick_subjects(&same_class);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].raw_score, 0.9);

        // 跨类高度重叠（如 bird 0.72 误检 + flower 0.65 真框）→ 检测阶段都保留，
        // 留给管线交叉验证剔除误检后再做跨类去重
        let cross_class = vec![
            cand(BBox::new(0.1, 0.1, 0.4, 0.4), 0.72, 1),
            cand(BBox::new(0.11, 0.11, 0.41, 0.41), 0.65, 12),
        ];
        let out = pick_subjects(&cross_class);
        assert_eq!(out.len(), 2, "跨类重叠框在检测阶段不应提前去重");
        assert_eq!(out[0].class_name, "bird");
        assert_eq!(out[1].class_name, "flower");
    }

    #[test]
    fn test_pick_subjects_suppresses_seam_clipped_fragment_even_with_higher_score() {
        // 完整鸟框 [0.40, 0.50, 0.52, 0.60]（未贴缝，分 0.75）
        // 贴切片中缝的鸟头半框 [0.47, 0.51, 0.515, 0.58]（IoU≈0.26 < 0.5，但 100% 落在完整框内且贴缝）
        // 即使半框置信度略高（0.80），反向清理也应剔除贴缝半框、保留完整鸟框
        let full_bird = Candidate {
            bbox: BBox::new(0.40, 0.50, 0.52, 0.60),
            score: 0.75,
            class_id: CLASS_ID_BIRD,
            clipped_at_seam: false,
        };
        let seam_head = Candidate {
            bbox: BBox::new(0.47, 0.51, 0.515, 0.58),
            score: 0.80,
            class_id: CLASS_ID_BIRD,
            clipped_at_seam: true,
        };
        // 紧邻的另一只独立麻雀（有轻微重叠但绝非包含关系）必须完整保留
        let neighbor_bird = Candidate {
            bbox: BBox::new(0.51, 0.51, 0.62, 0.61),
            score: 0.70,
            class_id: CLASS_ID_BIRD,
            clipped_at_seam: false,
        };
        let out = pick_subjects(&[full_bird, seam_head, neighbor_bird]);
        assert_eq!(out.len(), 2, "贴缝半框应被剔除，邻近独立麻雀必须保留");
        assert!((out[0].bbox.x1 - 0.40).abs() < 1e-6);
        assert!((out[1].bbox.x1 - 0.51).abs() < 1e-6);
    }

    #[test]
    fn test_pick_subjects_unclipped_full_bird_beats_higher_score_seam_halves() {
        // 实测场景（Anas-2 灰雁跨中缝）：完整灰雁 [0.39, 0.58, 0.63, 0.76]（分 0.89，未贴缝），
        // 右半片截断框 [0.46, 0.58, 0.63, 0.76]（分 0.91，贴左缝）与左半片截断框 [0.39, 0.63, 0.54, 0.75]（分 0.79，贴右缝）
        // 未贴缝完整框必须优先入列，同时吞掉左右两半片，绝不裂成两个重复主体。
        let full_goose = Candidate {
            bbox: BBox::new(0.39, 0.58, 0.63, 0.76),
            score: 0.89,
            class_id: CLASS_ID_BIRD,
            clipped_at_seam: false,
        };
        let right_half = Candidate {
            bbox: BBox::new(0.46, 0.58, 0.63, 0.76),
            score: 0.91,
            class_id: CLASS_ID_BIRD,
            clipped_at_seam: true,
        };
        let left_half = Candidate {
            bbox: BBox::new(0.39, 0.63, 0.54, 0.75),
            score: 0.79,
            class_id: CLASS_ID_BIRD,
            clipped_at_seam: true,
        };
        let out = pick_subjects(&[right_half, full_goose, left_half]);
        assert_eq!(out.len(), 1, "跨缝一只灰雁应合并为单个完整主体，不能裂成两半");
        assert!((out[0].bbox.x1 - 0.39).abs() < 1e-6);
        assert!((out[0].bbox.x2 - 0.63).abs() < 1e-6);
    }

    #[test]
    fn test_pick_subjects_caps_at_max_candidates_and_empty() {
        // 30 个互不重叠的框 → 截断到宽松上限 MAX_CANDIDATES（24）
        let mut cands = Vec::new();
        for i in 0..30u32 {
            let x = (i % 6) as f32 * 0.16 + 0.01;
            let y = (i / 6) as f32 * 0.18 + 0.01;
            cands.push(cand(
                BBox::new(x, y, x + 0.1, y + 0.1),
                0.95 - i as f32 * 0.01,
                1,
            ));
        }
        let out = pick_subjects(&cands);
        assert_eq!(out.len(), MAX_CANDIDATES);
        assert!(pick_subjects(&[]).is_empty());
    }

    fn det_box(x1: f32, y1: f32, x2: f32, y2: f32, score: f32) -> DetectionResult {
        DetectionResult {
            bbox: BBox::new(x1, y1, x2, y2),
            raw_score: score,
            class_name: "bird",
        }
    }

    #[test]
    fn test_generate_tile_grid_2x2_and_3x3_coverage_and_overlap() {
        for grid_n in [2u32, 3u32] {
            let (w, h) = (2048u32, 1365u32);
            let tiles = generate_tile_grid(w, h, grid_n, DEFAULT_TILE_OVERLAP);
            assert_eq!(tiles.len(), (grid_n * grid_n) as usize);

            // 验证每片合法不越界
            for t in &tiles {
                assert!(t.w > 0 && t.h > 0);
                assert!(t.x + t.w <= w, "x+w 越界: {t:?}");
                assert!(t.y + t.h <= h, "y+h 越界: {t:?}");
            }

            // 验证首尾贴齐图边
            let n = grid_n as usize;
            assert_eq!(tiles[0].x, 0);
            assert_eq!(tiles[0].y, 0);
            assert_eq!(tiles[n - 1].x + tiles[n - 1].w, w);
            assert_eq!(tiles[n * (n - 1)].y + tiles[n * (n - 1)].h, h);

            // 验证相邻片存在 ~15% 重叠且无任何漏边
            for col in 0..(n - 1) {
                let left = tiles[col];
                let right = tiles[col + 1];
                assert!(right.x < left.x + left.w, "水平相邻切片必须重叠");
                let ov_ratio = (left.x + left.w - right.x) as f32 / left.w as f32;
                assert!(
                    (ov_ratio - DEFAULT_TILE_OVERLAP).abs() < 0.02,
                    "水平重叠率偏离 15%: {ov_ratio}"
                );
            }
            for r_idx in 0..(n - 1) {
                let top = tiles[r_idx * n];
                let bottom = tiles[(r_idx + 1) * n];
                assert!(bottom.y < top.y + top.h, "垂直相邻切片必须重叠");
                let ov_ratio = (top.y + top.h - bottom.y) as f32 / top.h as f32;
                assert!(
                    (ov_ratio - DEFAULT_TILE_OVERLAP).abs() < 0.02,
                    "垂直重叠率偏离 15%: {ov_ratio}"
                );
            }
        }
    }

    #[test]
    fn test_generate_tile_grid_small_and_degenerate_images() {
        assert!(generate_tile_grid(0, 100, 2, 0.15).is_empty());
        assert!(generate_tile_grid(100, 0, 2, 0.15).is_empty());
        assert_eq!(
            generate_tile_grid(100, 80, 1, 0.15),
            vec![TileRect { x: 0, y: 0, w: 100, h: 80 }]
        );

        // 极小图（5×3、1×1）下 3×3 切片不能越界或出现零宽/零高，且仍覆盖全部像素
        for (w, h) in [(5u32, 3u32), (2, 2), (1, 1)] {
            let tiles = generate_tile_grid(w, h, 3, 0.15);
            assert_eq!(tiles.len(), 9);
            for t in &tiles {
                assert!(t.w >= 1 && t.h >= 1);
                assert!(t.x + t.w <= w && t.y + t.h <= h, "小图切片越界: {t:?} in {w}x{h}");
            }
            // 逐像素确认无遗漏
            for py in 0..h {
                for px in 0..w {
                    assert!(
                        tiles.iter().any(|t| px >= t.x && px < t.x + t.w && py >= t.y && py < t.y + t.h),
                        "像素 ({px},{py}) 未被任何切片覆盖"
                    );
                }
            }
        }
    }

    #[test]
    fn test_map_tile_bbox_to_full_roundtrip_and_clamp() {
        let (img_w, img_h) = (2000u32, 1000u32);
        let tile = TileRect { x: 800, y: 400, w: 1200, h: 600 };

        // 源图上已知框：(1100, 550) → (1400, 700)
        // 全图归一化：(0.55, 0.55) → (0.70, 0.70)
        // 切片内归一化：((1100-800)/1200, (550-400)/600) = (0.25, 0.25) → (0.50, 0.50)
        let tile_box = BBox::new(0.25, 0.25, 0.50, 0.50);
        let full = map_tile_bbox_to_full(tile_box, tile, img_w, img_h);
        assert!((full.x1 - 0.55).abs() < 1e-6);
        assert!((full.y1 - 0.55).abs() < 1e-6);
        assert!((full.x2 - 0.70).abs() < 1e-6);
        assert!((full.y2 - 0.70).abs() < 1e-6);

        // 贴边切片满幅 (0..1) → 精确落回切片占全图的比例
        let full_tile = map_tile_bbox_to_full(BBox::new(0.0, 0.0, 1.0, 1.0), tile, img_w, img_h);
        assert!((full_tile.x1 - 0.40).abs() < 1e-6);
        assert!((full_tile.y1 - 0.40).abs() < 1e-6);
        assert!((full_tile.x2 - 1.0).abs() < 1e-6);
        assert!((full_tile.y2 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_cross_tile_dedup_keeps_higher_score_and_respects_tiled_limit() {
        let (img_w, img_h) = (2000u32, 1000u32);
        let tiles = generate_tile_grid(img_w, img_h, 2, DEFAULT_TILE_OVERLAP);
        let left_tile = tiles[0];
        let right_tile = tiles[1];

        // 同一只鸟落在左右两片的重叠区：全图像素 (960, 200) → (1060, 300)
        let to_tile_px = |px: f32, origin: u32, len: u32| (px - origin as f32) / len as f32 * 640.0;
        let flat_left = row(
            to_tile_px(960.0, left_tile.x, left_tile.w),
            to_tile_px(200.0, left_tile.y, left_tile.h),
            to_tile_px(1060.0, left_tile.x, left_tile.w),
            to_tile_px(300.0, left_tile.y, left_tile.h),
            0.72,
            1.0,
        );
        // 右片同鸟略微偏移 2px 但置信度更高 0.89
        let flat_right = row(
            to_tile_px(962.0, right_tile.x, right_tile.w),
            to_tile_px(202.0, right_tile.y, right_tile.h),
            to_tile_px(1062.0, right_tile.x, right_tile.w),
            to_tile_px(302.0, right_tile.y, right_tile.h),
            0.89,
            1.0,
        );

        let mut all = parse_and_map_tile_candidates(&flat_left, left_tile, img_w, img_h);
        all.extend(parse_and_map_tile_candidates(&flat_right, right_tile, img_w, img_h));
        let picked = pick_subjects_with_limit(&all, TILED_MAX_CANDIDATES);
        assert_eq!(picked.len(), 1, "跨片重叠区同一只鸟应合并为 1 个框");
        assert!((picked[0].raw_score - 0.89).abs() < 1e-6, "去重应保留高分框");

        // 50 个互不重叠的切片候选：TILED_MAX_CANDIDATES(64) 全部保留，而非被 24 截断
        let mut many = Vec::new();
        for i in 0..50u32 {
            let x = (i % 10) as f32 * 0.095 + 0.01;
            let y = (i / 10) as f32 * 0.18 + 0.01;
            many.push(cand(
                BBox::new(x, y, x + 0.05, y + 0.08),
                0.95 - i as f32 * 0.01,
                1,
            ));
        }
        let picked_many = pick_subjects_with_limit(&many, TILED_MAX_CANDIDATES);
        assert_eq!(picked_many.len(), 50);
    }

    #[test]
    fn test_tile_full_box_not_dropped_as_full_frame_background() {
        let (img_w, img_h) = (2000u32, 2000u32);
        let tiles = generate_tile_grid(img_w, img_h, 2, DEFAULT_TILE_OVERLAP);

        // 左上切片里一只大鸟几乎占满整块切片（切片内面积 ~96%），但映射回全图仅占 ~29%
        let flat_large_bird_in_tile = row(6.0, 6.0, 634.0, 634.0, 0.85, 1.0);
        // 整图检测里另有一只小鸟（全图面积 ~2%）与一个整图背景树冠（全图面积 ~98%）
        let mut all = parse_and_map_tile_candidates(&flat_large_bird_in_tile, tiles[0], img_w, img_h);
        all.push(cand(BBox::new(0.75, 0.75, 0.90, 0.90), 0.70, 1));
        all.push(cand(BBox::new(0.0, 0.0, 0.99, 0.99), 0.90, 13));

        let picked = pick_subjects_with_limit(&all, TILED_MAX_CANDIDATES);
        assert_eq!(picked.len(), 2, "整图背景框应剔除，但占满单片的大鸟框必须保留");
        assert!(picked.iter().all(|d| d.class_name == "bird"));
        assert!((picked[0].raw_score - 0.85).abs() < 1e-6);
    }

    #[test]
    fn test_choose_tile_grid_modes_and_boundaries() {
        let normal_bird = det_box(0.2, 0.2, 0.5, 0.6, 0.9); // 面积 0.12 ≥ 0.08（特写大鸟）
        let medium_bird = det_box(0.2, 0.2, 0.4, 0.45, 0.8); // 面积 0.05 ∈ [0.02, 0.08)
        let small_bird = det_box(0.1, 0.1, 0.2, 0.25, 0.7); // 面积 0.015 < 0.02
        let exact_threshold_bird = det_box(0.1, 0.1, 0.3, 0.2, 0.7); // 面积 0.02（边界不触发）
        let backdrop_tree = DetectionResult {
            bbox: BBox::new(0.0, 0.0, 0.95, 0.90), // 面积 0.855 ≥ 0.70
            raw_score: 0.6,
            class_name: "tree",
        };

        // 普通单鸟照（Auto）：不触发切片
        assert_eq!(
            choose_tile_grid(2048, 1365, &[normal_bird.clone()], TileDetectionMode::Auto),
            None
        );
        // 整图 0 框（Auto）：≥640px 触发 2×2 切片救场，避免群鸟/小鸟直接退整图；<640px 小图不切
        assert_eq!(
            choose_tile_grid(2048, 1365, &[], TileDetectionMode::Auto),
            Some(2)
        );
        assert_eq!(
            choose_tile_grid(1024, 682, &[], TileDetectionMode::Auto),
            Some(2)
        );
        assert_eq!(
            choose_tile_grid(320, 240, &[], TileDetectionMode::Auto),
            None
        );
        // 仅有大幅背景框（面积 ≥ 0.70）且 ≥640px：同样触发 2×2 切片救场
        assert_eq!(
            choose_tile_grid(1024, 682, &[backdrop_tree], TileDetectionMode::Auto),
            Some(2)
        );
        // 单鸟面积恰好 = 0.02（边界）：不触发
        assert_eq!(
            choose_tile_grid(2048, 1365, &[exact_threshold_bird], TileDetectionMode::Auto),
            None
        );
        // 存在小鸟框（面积 < 0.02）：触发 2×2
        assert_eq!(
            choose_tile_grid(2048, 1365, &[small_bird], TileDetectionMode::Auto),
            Some(2)
        );
        // 零碎背景树叶或鸟旁零星小浆果（面积 < 0.02）不应让普通单鸟特写白触发切片
        let tiny_leaf = DetectionResult {
            bbox: BBox::new(0.65, 0.35, 0.72, 0.55), // 面积 0.014 < 0.02
            raw_score: 0.30,
            class_name: "leaf",
        };
        let tiny_berry = DetectionResult {
            bbox: BBox::new(0.14, 0.71, 0.22, 0.83), // 面积 0.0096 < 0.02
            raw_score: 0.28,
            class_name: "fruit",
        };
        assert_eq!(
            choose_tile_grid(
                1024,
                682,
                &[normal_bird.clone(), tiny_leaf],
                TileDetectionMode::Auto
            ),
            None
        );
        assert_eq!(
            choose_tile_grid(
                1024,
                682,
                &[normal_bird.clone(), tiny_berry.clone()],
                TileDetectionMode::Auto
            ),
            None
        );
        // 纯植物图（无动物主体）中的小花/小果仍可正常触发 2×2 切片
        assert_eq!(
            choose_tile_grid(1024, 682, &[tiny_berry], TileDetectionMode::Auto),
            Some(2)
        );
        // 3 只大特写鸟（面积 ≥ 0.08 且 < 4 框）：不触发
        let three_large_birds = vec![normal_bird.clone(); 3];
        assert_eq!(
            choose_tile_grid(2048, 1365, &three_large_birds, TileDetectionMode::Auto),
            None
        );
        // 4 只普通鸟：触发 2×2
        let four_birds = vec![normal_bird.clone(); 4];
        assert_eq!(
            choose_tile_grid(2048, 1365, &four_birds, TileDetectionMode::Auto),
            Some(2)
        );
        // 6 只鸟：升 3×3
        let six_birds = vec![normal_bird.clone(); 6];
        assert_eq!(
            choose_tile_grid(2048, 1365, &six_birds, TileDetectionMode::Auto),
            Some(3)
        );
        // 高清图（≥ 1920px）+ ≥2 只含中小主体（面积 < 0.08）：触发 2×2；低分辨率或 2 只特写大鸟不触发
        let two_medium_birds = vec![medium_bird.clone(); 2];
        assert_eq!(
            choose_tile_grid(1919, 1280, &two_medium_birds, TileDetectionMode::Auto),
            None
        );
        assert_eq!(
            choose_tile_grid(1920, 1280, &[medium_bird.clone()], TileDetectionMode::Auto),
            None
        );
        assert_eq!(
            choose_tile_grid(1920, 1280, &two_medium_birds, TileDetectionMode::Auto),
            Some(2)
        );
        assert_eq!(
            choose_tile_grid(2048, 1365, &[normal_bird.clone(), normal_bird.clone()], TileDetectionMode::Auto),
            None
        );

        // Off 始终关闭
        assert_eq!(
            choose_tile_grid(4000, 3000, &six_birds, TileDetectionMode::Off),
            None
        );
        assert_eq!(
            choose_tile_grid(2048, 1365, &[], TileDetectionMode::Off),
            None
        );
        // Always：少于 6 框用 2×2，≥ 6 框用 3×3
        assert_eq!(
            choose_tile_grid(2048, 1365, &[normal_bird], TileDetectionMode::Always),
            Some(2)
        );
        assert_eq!(
            choose_tile_grid(2048, 1365, &six_birds, TileDetectionMode::Always),
            Some(3)
        );
    }
}
