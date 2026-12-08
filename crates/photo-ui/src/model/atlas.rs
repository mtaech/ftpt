//! 鸟种名录与标本档案（Species Atlas / Life List）纯逻辑与分类解析。
//!
//! 负责：
//! - 懒加载离线 `data/taxon/taxonomy.json` + `data/taxon/zh_names.json` 并结合可选 `bird_catalog.db`
//!   将 `global.db` 的物种名补全为中文名 / 拉丁双名法学名 / 目科属层级（缺失数据文件时优雅回退）；
//! - 名录检索（匹配中文名 / 拉丁学名 / 目科属）、按科筛选、三种排序（照片数 / 最近目击 / 按科分组）
//!   与可折叠科分组聚合；
//! - 12 个月目击频次归一化与日期跨度格式化（零中点 `·`）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use parking_lot::Mutex;
use photo_engine::global_db::SpeciesStat;
use serde::Deserialize;

/// 未映射到具体分类科时的统一回退科名。
pub const FALLBACK_FAMILY_CN: &str = "其他";

/// 全年 12 个月标签（下标 `0..12` 对应 1 月至 12 月）。
pub const MONTH_LABELS: [&str; 12] = [
    "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
];

/// 鸟种名录左侧索引列表的排序方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AtlasSortMode {
    /// 按照片数量降序（默认）
    #[default]
    PhotoCount,
    /// 按最近目击日期降序
    Recent,
    /// 按生物分类「科」分组
    ByFamily,
}

impl AtlasSortMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::PhotoCount => "照片数",
            Self::Recent => "最近目击",
            Self::ByFamily => "按科分组",
        }
    }
}

/// 单个物种的分类学元数据（中文名 / 拉丁双名法学名 / 目科属层级）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpeciesTaxonInfo {
    /// 中文标准名
    pub cn_name: String,
    /// 拉丁双名法学名（UI 层以斜体呈现）
    pub latin_name: Option<String>,
    /// 所属科中文名（如「翠鸟科」；无映射时由 `family_display()` 回退「其他」）
    pub family_cn: Option<String>,
    /// 所属科拉丁名（如「Alcedinidae」）
    pub family_latin: Option<String>,
    /// 所属目中文名（如「佛法僧目」）
    pub order_cn: Option<String>,
    /// 所属属中文名（如「翠鸟属」）
    pub genus_cn: Option<String>,
}

impl SpeciesTaxonInfo {
    /// 展示用科名：有中文科名则取中文科名，否则回退「其他」。
    pub fn family_display(&self) -> &str {
        self.family_cn
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(FALLBACK_FAMILY_CN)
    }
}

/// 名录列表单条融合记录（聚合统计 + 分类学元数据）。
#[derive(Debug, Clone, PartialEq)]
pub struct AtlasEntry {
    pub stat: SpeciesStat,
    pub taxon: SpeciesTaxonInfo,
}

/// 按科分组后的科级聚合区块。
#[derive(Debug, Clone, PartialEq)]
pub struct AtlasFamilyGroup {
    pub family_cn: String,
    pub family_latin: Option<String>,
    pub entries: Vec<AtlasEntry>,
    pub total_photos: i64,
}

// ── 离线分类解析器（taxonomy.json + zh_names.json + 可选 bird_catalog.db）──

#[derive(Deserialize)]
struct RawTaxonRecord {
    ranks: Vec<String>,
}

/// 离线分类学索引（纯内存，支持从 JSON 构造以便单测与测试环境优雅降级）。
#[derive(Debug, Default)]
pub struct AtlasTaxonomy {
    /// 拉丁种名 -> (order_latin, family_latin, genus_latin)
    species_ranks: HashMap<String, (String, String, String)>,
    /// 拉丁属名 -> (order_latin, family_latin)（兜底 `taxonomy.json` 未收录但同属的物种，如白鹭 / 苍鹭）
    genus_ranks: HashMap<String, (String, String)>,
    /// 拉丁名（目 / 科 / 属 / 种）-> 中文名
    zh_by_latin: HashMap<String, String>,
    /// 中文名 -> 拉丁名（按双名法优先、taxonomy 命中优先建反查索引）
    latin_by_cn: HashMap<String, String>,
}

impl AtlasTaxonomy {
    /// 从 `taxonomy.json` 与 `zh_names.json` 原文解析索引；任一内容缺失或非法时安全跳过。
    pub fn from_json_str(taxonomy_json: &str, zh_names_json: &str) -> Self {
        let mut species_ranks: HashMap<String, (String, String, String)> = HashMap::new();
        let mut genus_ranks: HashMap<String, (String, String)> = HashMap::new();

        if let Ok(raw_tax) = serde_json::from_str::<HashMap<String, RawTaxonRecord>>(taxonomy_json) {
            for (latin, rec) in raw_tax {
                // BioCLIP 7 级路径：[Kingdom, Phylum, Class, Order, Family, Genus, Species]
                if rec.ranks.len() >= 6 {
                    let order = rec.ranks[3].trim().to_string();
                    let family = rec.ranks[4].trim().to_string();
                    let genus = rec.ranks[5].trim().to_string();
                    if !genus.is_empty() && !family.is_empty() {
                        genus_ranks
                            .entry(genus.clone())
                            .or_insert_with(|| (order.clone(), family.clone()));
                    }
                    species_ranks.insert(latin, (order, family, genus));
                }
            }
        }

        let zh_by_latin: HashMap<String, String> =
            serde_json::from_str(zh_names_json).unwrap_or_default();

        // 构造中文名 -> 拉丁名反查表：优先级 = taxonomy 命中种 > 双名法种名 > 其他
        let mut latin_by_cn: HashMap<String, String> = HashMap::new();
        let rank_priority = |latin: &str| -> u8 {
            if species_ranks.contains_key(latin) {
                3
            } else if latin.contains(' ') {
                2
            } else {
                1
            }
        };
        for (latin, cn) in &zh_by_latin {
            let cn_key = cn.trim();
            if cn_key.is_empty() {
                continue;
            }
            let new_prio = rank_priority(latin);
            match latin_by_cn.get(cn_key) {
                Some(existing) if rank_priority(existing) >= new_prio => {}
                _ => {
                    latin_by_cn.insert(cn_key.to_string(), latin.clone());
                }
            }
        }

        Self {
            species_ranks,
            genus_ranks,
            zh_by_latin,
            latin_by_cn,
        }
    }

    /// 从资产目录加载 `taxonomy.json` + `zh_names.json`；文件不存在时优雅返回空索引。
    pub fn load_from_dir(taxon_dir: &Path) -> Self {
        let tax_str = std::fs::read_to_string(taxon_dir.join("taxonomy.json")).unwrap_or_default();
        let zh_str = std::fs::read_to_string(taxon_dir.join("zh_names.json")).unwrap_or_default();
        if tax_str.is_empty() && zh_str.is_empty() {
            return Self::default();
        }
        Self::from_json_str(&tax_str, &zh_str)
    }

    /// 结合可选名录库反查的 `catalog_latin`，解析物种的完整分类信息。
    pub fn resolve_with_latin(
        &self,
        cn_name: &str,
        catalog_latin: Option<String>,
    ) -> SpeciesTaxonInfo {
        let trimmed = cn_name.trim();
        let latin_name = catalog_latin
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| self.latin_by_cn.get(trimmed).cloned())
            .or_else(|| {
                // `global.db` 在无中文名时会直接存拉丁学名
                if trimmed.is_ascii()
                    && trimmed.contains(' ')
                    && (self.species_ranks.contains_key(trimmed)
                        || self.zh_by_latin.contains_key(trimmed)
                        || trimmed
                            .split_whitespace()
                            .next()
                            .is_some_and(|g| self.genus_ranks.contains_key(g)))
                {
                    Some(trimmed.to_string())
                } else {
                    None
                }
            });

        let (order_latin, family_latin, genus_latin) = match latin_name.as_deref() {
            Some(lat) => {
                if let Some((o, f, g)) = self.species_ranks.get(lat) {
                    (
                        non_empty(o),
                        non_empty(f),
                        non_empty(g),
                    )
                } else if let Some(genus) = lat.split_whitespace().next() {
                    if let Some((o, f)) = self.genus_ranks.get(genus) {
                        (non_empty(o), non_empty(f), non_empty(genus))
                    } else {
                        (None, None, non_empty(genus))
                    }
                } else {
                    (None, None, None)
                }
            }
            None => (None, None, None),
        };

        let order_cn = order_latin.as_deref().and_then(|o| {
            self.zh_by_latin
                .get(o)
                .cloned()
                .or_else(|| avian_order_zh(o).map(str::to_string))
        });
        let family_cn = family_latin
            .as_deref()
            .and_then(|f| self.zh_by_latin.get(f).cloned());
        let genus_cn = genus_latin
            .as_deref()
            .and_then(|g| self.zh_by_latin.get(g).cloned());

        SpeciesTaxonInfo {
            cn_name: trimmed.to_string(),
            latin_name,
            family_cn,
            family_latin,
            order_cn,
            genus_cn,
        }
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// 常见鸟类与野生动物「目」中文名回退表（`zh_names.json` 对高阶目名覆盖较少）。
fn avian_order_zh(order_latin: &str) -> Option<&'static str> {
    match order_latin.to_ascii_lowercase().as_str() {
        "passeriformes" => Some("雀形目"),
        "coraciiformes" => Some("佛法僧目"),
        "pelecaniformes" => Some("鹈形目"),
        "ciconiiformes" => Some("鹳形目"),
        "accipitriformes" => Some("鹰形目"),
        "strigiformes" => Some("鸮形目"),
        "charadriiformes" => Some("鸻形目"),
        "anseriformes" => Some("雁形目"),
        "galliformes" => Some("鸡形目"),
        "columbiformes" => Some("鸽形目"),
        "gruiformes" => Some("鹤形目"),
        "piciformes" => Some("啄木鸟目"),
        "cuculiformes" => Some("鹃形目"),
        "falconiformes" => Some("隼形目"),
        "podicipediformes" => Some("䴙䴘目"),
        "suliformes" => Some("鲣鸟目"),
        "apodiformes" => Some("雨燕目"),
        "caprimulgiformes" => Some("夜鹰目"),
        "bucerotiformes" => Some("犀鸟目"),
        "trogoniformes" => Some("咬鹃目"),
        "psittaciformes" => Some("鹦形目"),
        "gaviiformes" => Some("潜鸟目"),
        "procellariiformes" => Some("鹱形目"),
        "otidiformes" => Some("鸨形目"),
        "pterocliformes" => Some("沙鸡目"),
        "carnivora" => Some("食肉目"),
        "rodentia" => Some("啮齿目"),
        "artiodactyla" => Some("偶蹄目"),
        "lepidoptera" => Some("鳞翅目"),
        "coleoptera" => Some("鞘翅目"),
        "hymenoptera" => Some("膜翅目"),
        "odonata" => Some("蜻蜓目"),
        _ => None,
    }
}

struct GlobalAtlasResolver {
    taxonomy: AtlasTaxonomy,
    catalog: Option<Mutex<photo_recognize::CatalogDb>>,
    cache: Mutex<HashMap<String, SpeciesTaxonInfo>>,
}

static ATLAS_RESOLVER: OnceLock<GlobalAtlasResolver> = OnceLock::new();

fn global_resolver() -> &'static GlobalAtlasResolver {
    ATLAS_RESOLVER.get_or_init(|| {
        let Some(root) = crate::state::app_state::data_root() else {
            return GlobalAtlasResolver {
                taxonomy: AtlasTaxonomy::default(),
                catalog: None,
                cache: Mutex::new(HashMap::new()),
            };
        };
        let taxonomy = AtlasTaxonomy::load_from_dir(&root.join("data").join("taxon"));
        let catalog = photo_recognize::CatalogDb::open(&root.join("data").join("bird_catalog.db"))
            .ok()
            .map(Mutex::new);
        GlobalAtlasResolver {
            taxonomy,
            catalog,
            cache: Mutex::new(HashMap::new()),
        }
    })
}

/// 进程内缓存解析单个物种的分类学元数据（首次打开名录页懒加载一次，后续渲染帧 O(1) 命中）。
pub fn resolve_species_taxon(cn_name: &str) -> SpeciesTaxonInfo {
    let key = cn_name.trim();
    if key.is_empty() {
        return SpeciesTaxonInfo::default();
    }
    let resolver = global_resolver();
    if let Some(hit) = resolver.cache.lock().get(key).cloned() {
        return hit;
    }
    let catalog_latin = resolver
        .catalog
        .as_ref()
        .and_then(|db| db.lock().lookup_latin_by_cn(key));
    let info = resolver.taxonomy.resolve_with_latin(key, catalog_latin);
    resolver.cache.lock().insert(key.to_string(), info.clone());
    info
}

// ── 日期格式化 / 筛选 / 排序 / 按科分组 / 12 月节律归一化（纯函数）──

/// 将 `SpeciesStat.first_date` / `last_date` 等原始日期字符串规范化为 `YYYY-MM-DD`（或 `YYYY-MM`）。
pub fn format_ymd(raw: &str) -> Option<String> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 7 || !matches!(bytes[4], b'-' | b':' | b'/') {
        return None;
    }
    let year: u32 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    if !(1000..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    if bytes.len() >= 10 && matches!(bytes[7], b'-' | b':' | b'/') {
        if let Some(day_s) = s.get(8..10)
            && let Ok(day) = day_s.parse::<u32>()
            && (1..=31).contains(&day)
        {
            return Some(format!("{year:04}-{month:02}-{day:02}"));
        }
        return None;
    }
    if bytes.len() == 7 {
        return Some(format!("{year:04}-{month:02}"));
    }
    None
}

/// 格式化首末目击日期跨度（同日仅显示单日，跨日以 `/` 分隔，严禁中点 `·`）。
pub fn format_date_span(first: Option<&str>, last: Option<&str>) -> Option<String> {
    let f = first.and_then(format_ymd);
    let l = last.and_then(format_ymd);
    match (f, l) {
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(a), Some(b)) => Some(format!("{a} / {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// 提取名录中所有出现过的科及物种数：非回退科按种数降序 + 名称升序排列，「其他」始终排末尾。
pub fn distinct_families(entries: &[AtlasEntry]) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        *counts
            .entry(entry.taxon.family_display().to_string())
            .or_insert(0) += 1;
    }
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    out.sort_by(|(a_name, a_cnt), (b_name, b_cnt)| {
        let a_fb = a_name == FALLBACK_FAMILY_CN;
        let b_fb = b_name == FALLBACK_FAMILY_CN;
        a_fb.cmp(&b_fb)
            .then_with(|| b_cnt.cmp(a_cnt))
            .then_with(|| a_name.cmp(b_name))
    });
    out
}

/// 按关键词（中文名 / 拉丁学名 / 目科属）与科过滤器筛选名录条目。
pub fn filter_entries(
    entries: &[AtlasEntry],
    query: &str,
    family_filter: Option<&str>,
) -> Vec<AtlasEntry> {
    let q = query.trim().to_lowercase();
    entries
        .iter()
        .filter(|entry| {
            if let Some(fam) = family_filter
                && entry.taxon.family_display() != fam
            {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            let matches = |opt: Option<&str>| {
                opt.is_some_and(|s| s.to_lowercase().contains(&q))
            };
            entry.stat.species_name.to_lowercase().contains(&q)
                || entry.taxon.cn_name.to_lowercase().contains(&q)
                || entry.taxon.family_display().to_lowercase().contains(&q)
                || matches(entry.taxon.latin_name.as_deref())
                || matches(entry.taxon.family_latin.as_deref())
                || matches(entry.taxon.order_cn.as_deref())
                || matches(entry.taxon.genus_cn.as_deref())
        })
        .cloned()
        .collect()
}

/// 原地按指定模式排序名录条目。
pub fn sort_entries(entries: &mut [AtlasEntry], mode: AtlasSortMode) {
    match mode {
        AtlasSortMode::PhotoCount => {
            entries.sort_by(|a, b| {
                b.stat
                    .photo_count
                    .cmp(&a.stat.photo_count)
                    .then_with(|| a.stat.species_name.cmp(&b.stat.species_name))
            });
        }
        AtlasSortMode::Recent => {
            entries.sort_by(|a, b| {
                let da = a.stat.last_date.as_deref().and_then(format_ymd);
                let db = b.stat.last_date.as_deref().and_then(format_ymd);
                db.cmp(&da)
                    .then_with(|| b.stat.photo_count.cmp(&a.stat.photo_count))
                    .then_with(|| a.stat.species_name.cmp(&b.stat.species_name))
            });
        }
        AtlasSortMode::ByFamily => {
            entries.sort_by(|a, b| {
                let fa = a.taxon.family_display();
                let fb = b.taxon.family_display();
                let a_fb = fa == FALLBACK_FAMILY_CN;
                let b_fb = fb == FALLBACK_FAMILY_CN;
                a_fb.cmp(&b_fb)
                    .then_with(|| fa.cmp(fb))
                    .then_with(|| b.stat.photo_count.cmp(&a.stat.photo_count))
                    .then_with(|| a.stat.species_name.cmp(&b.stat.species_name))
            });
        }
    }
}

/// 将筛选后的条目按「科」聚合成有序分组（非回退科按总照片数降序 + 科名升序，「其他」排末尾）。
pub fn group_by_family(entries: &[AtlasEntry]) -> Vec<AtlasFamilyGroup> {
    let mut map: HashMap<String, AtlasFamilyGroup> = HashMap::new();
    for entry in entries {
        let fam_cn = entry.taxon.family_display().to_string();
        let grp = map.entry(fam_cn.clone()).or_insert_with(|| AtlasFamilyGroup {
            family_cn: fam_cn,
            family_latin: entry.taxon.family_latin.clone(),
            entries: Vec::new(),
            total_photos: 0,
        });
        if grp.family_latin.is_none() && entry.taxon.family_latin.is_some() {
            grp.family_latin = entry.taxon.family_latin.clone();
        }
        grp.total_photos += entry.stat.photo_count;
        grp.entries.push(entry.clone());
    }
    let mut groups: Vec<AtlasFamilyGroup> = map.into_values().collect();
    for grp in &mut groups {
        sort_entries(&mut grp.entries, AtlasSortMode::PhotoCount);
    }
    groups.sort_by(|a, b| {
        let a_fb = a.family_cn == FALLBACK_FAMILY_CN;
        let b_fb = b.family_cn == FALLBACK_FAMILY_CN;
        a_fb.cmp(&b_fb)
            .then_with(|| b.total_photos.cmp(&a.total_photos))
            .then_with(|| a.family_cn.cmp(&b.family_cn))
    });
    groups
}

/// 将 12 个月目击频次归一化到 `[0.0, 1.0]`（全零时返回全 `0.0`）。
pub fn normalize_monthly_cadence(counts: &[usize; 12]) -> [f32; 12] {
    let max_count = counts.iter().copied().max().unwrap_or(0);
    if max_count == 0 {
        return [0.0; 12];
    }
    let denom = max_count as f32;
    let mut out = [0.0f32; 12];
    for (i, &c) in counts.iter().enumerate() {
        out[i] = (c as f32 / denom).clamp(0.0, 1.0);
    }
    out
}

/// 返回全年观测频次最高的月份（1-based 月份与计数）；全零返回 `None`。
pub fn peak_month(counts: &[usize; 12]) -> Option<(usize, usize)> {
    let mut best_idx = 0usize;
    let mut best_val = 0usize;
    for (i, &c) in counts.iter().enumerate() {
        if c > best_val {
            best_val = c;
            best_idx = i;
        }
    }
    if best_val == 0 {
        None
    } else {
        Some((best_idx + 1, best_val))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TAX: &str = r#"{
        "Alcedo atthis": {"ranks": ["Animalia", "Chordata", "Aves", "Coraciiformes", "Alcedinidae", "Alcedo", "Alcedo atthis"]},
        "Ardea purpurea": {"ranks": ["Animalia", "Chordata", "Aves", "Pelecaniformes", "Ardeidae", "Ardea", "Ardea purpurea"]},
        "Asio otus": {"ranks": ["Animalia", "Chordata", "Aves", "Strigiformes", "Strigidae", "Asio", "Asio otus"]}
    }"#;

    const SAMPLE_ZH: &str = r#"{
        "Alcedo atthis": "普通翠鸟",
        "Alcedinidae": "翠鸟科",
        "Alcedo": "翠鸟属",
        "Ardea": "鹭属",
        "Ardeidae": "鹭科",
        "Asio otus": "长耳鸮",
        "Strigidae": "鸱鸮科",
        "Asio": "耳鸮属"
    }"#;

    fn mk_entry(
        cn: &str,
        latin: Option<&str>,
        family_cn: Option<&str>,
        family_latin: Option<&str>,
        count: i64,
        first: Option<&str>,
        last: Option<&str>,
    ) -> AtlasEntry {
        AtlasEntry {
            stat: SpeciesStat {
                species_name: cn.to_string(),
                photo_count: count,
                first_date: first.map(str::to_string),
                last_date: last.map(str::to_string),
            },
            taxon: SpeciesTaxonInfo {
                cn_name: cn.to_string(),
                latin_name: latin.map(str::to_string),
                family_cn: family_cn.map(str::to_string),
                family_latin: family_latin.map(str::to_string),
                order_cn: None,
                genus_cn: None,
            },
        }
    }

    #[test]
    fn test_atlas_taxonomy_exact_genus_fallback_and_empty_graceful() {
        let tax = AtlasTaxonomy::from_json_str(SAMPLE_TAX, SAMPLE_ZH);

        // 精确命中 taxonomy.json + zh_names.json + 目名回退表
        let kingfisher = tax.resolve_with_latin("普通翠鸟", None);
        assert_eq!(kingfisher.latin_name.as_deref(), Some("Alcedo atthis"));
        assert_eq!(kingfisher.family_cn.as_deref(), Some("翠鸟科"));
        assert_eq!(kingfisher.family_latin.as_deref(), Some("Alcedinidae"));
        assert_eq!(kingfisher.order_cn.as_deref(), Some("佛法僧目"));
        assert_eq!(kingfisher.genus_cn.as_deref(), Some("翠鸟属"));

        // taxonomy.json 无该种但有同属（Ardea）→ 借助 catalog 学名走属级回退
        let heron = tax.resolve_with_latin("苍鹭", Some("Ardea cinerea".to_string()));
        assert_eq!(heron.latin_name.as_deref(), Some("Ardea cinerea"));
        assert_eq!(heron.family_cn.as_deref(), Some("鹭科"));
        assert_eq!(heron.family_latin.as_deref(), Some("Ardeidae"));
        assert_eq!(heron.order_cn.as_deref(), Some("鹈形目"));
        assert_eq!(heron.genus_cn.as_deref(), Some("鹭属"));

        // 未知物种回退「其他」
        let unknown = tax.resolve_with_latin("未知测试物种", None);
        assert_eq!(unknown.latin_name, None);
        assert_eq!(unknown.family_display(), FALLBACK_FAMILY_CN);

        // 缺失/损坏 JSON 优雅空降级
        let empty = AtlasTaxonomy::from_json_str("invalid", "");
        let fb = empty.resolve_with_latin("普通翠鸟", None);
        assert_eq!(fb.family_display(), FALLBACK_FAMILY_CN);
        assert_eq!(fb.latin_name, None);
    }

    #[test]
    fn test_atlas_filter_sort_and_family_grouping() {
        let entries = vec![
            mk_entry("普通翠鸟", Some("Alcedo atthis"), Some("翠鸟科"), Some("Alcedinidae"), 5, Some("2025-11-01"), Some("2026-11-18")),
            mk_entry("苍鹭", Some("Ardea cinerea"), Some("鹭科"), Some("Ardeidae"), 12, Some("2025:03:01 08:00:00"), Some("2026:06:10 09:00:00")),
            mk_entry("白鹭", Some("Egretta garzetta"), Some("鹭科"), Some("Ardeidae"), 8, Some("2026-01-05"), Some("2026-12-01")),
            mk_entry("测试杂项", None, None, None, 20, None, None),
        ];

        // 搜索支持中文、拉丁（忽略大小写）与科名
        assert_eq!(filter_entries(&entries, "alcedo", None).len(), 1);
        assert_eq!(filter_entries(&entries, "鹭科", None).len(), 2);
        assert_eq!(filter_entries(&entries, "普通翠鸟", None).len(), 1);
        // 科筛选
        assert_eq!(filter_entries(&entries, "", Some("鹭科")).len(), 2);
        assert_eq!(filter_entries(&entries, "", Some(FALLBACK_FAMILY_CN)).len(), 1);

        // 排序：Recent（最新目击在前，无日期垫底）
        let mut by_recent = entries.clone();
        sort_entries(&mut by_recent, AtlasSortMode::Recent);
        assert_eq!(by_recent[0].stat.species_name, "白鹭");
        assert_eq!(by_recent[1].stat.species_name, "普通翠鸟");
        assert_eq!(by_recent[2].stat.species_name, "苍鹭");
        assert_eq!(by_recent[3].stat.species_name, "测试杂项");

        // 按科分组：非回退科按总照片数降序，「其他」排末尾
        let groups = group_by_family(&entries);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].family_cn, "鹭科");
        assert_eq!(groups[0].total_photos, 20);
        assert_eq!(groups[0].entries[0].stat.species_name, "苍鹭");
        assert_eq!(groups[1].family_cn, "翠鸟科");
        assert_eq!(groups[2].family_cn, FALLBACK_FAMILY_CN);

        // distinct_families 顺序同样将「其他」置末
        let fams = distinct_families(&entries);
        assert_eq!(fams[0], ("鹭科".to_string(), 2));
        assert_eq!(fams[1], ("翠鸟科".to_string(), 1));
        assert_eq!(fams[2], (FALLBACK_FAMILY_CN.to_string(), 1));
    }

    #[test]
    fn test_atlas_date_span_and_monthly_cadence() {
        assert_eq!(
            format_date_span(Some("2025:11:04 07:00:00"), Some("2026-11-18T08:00:00")).as_deref(),
            Some("2025-11-04 / 2026-11-18")
        );
        assert_eq!(
            format_date_span(Some("2026-08-01"), Some("2026-08-01T15:00:00")).as_deref(),
            Some("2026-08-01")
        );
        assert_eq!(format_date_span(None, Some("bad")), None);

        let zeros = normalize_monthly_cadence(&[0; 12]);
        assert!(zeros.iter().all(|&v| v == 0.0));
        assert_eq!(peak_month(&[0; 12]), None);

        let counts = [0, 2, 0, 4, 0, 0, 0, 1, 0, 0, 4, 0];
        let norm = normalize_monthly_cadence(&counts);
        assert!((norm[1] - 0.5).abs() < 1e-6);
        assert!((norm[3] - 1.0).abs() < 1e-6);
        assert!((norm[7] - 0.25).abs() < 1e-6);
        assert_eq!(peak_month(&counts), Some((4, 4)));
    }
}
