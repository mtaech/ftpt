//! 名录查询：读取 bird_catalog.db 只读库，给识别结论补上名录主键与中文名。
//!
//! 表结构（2026-09-22 已瘦身，见 AGENTS「识别资产」）：
//! - `animal_info(id PK, latin_name, cn_name)` —— 物种信息
//!
//! BioCLIP 的标签本身就是学名，所以主路径是**按学名**查（[`CatalogDb::resolve_latin`]）：
//! 全物种下查不到是常态（本地名录只有 5.6 万条动物，植物/真菌都不在里面），
//! 查不到不是错误——识别结果照样成立，只是没有 taxon_id 与名录侧中文名。

use std::path::Path;

use photo_domain::{CnLevel, TaxonMatch};
use rusqlite::Connection;

use crate::RecognizeError;

/// 名录库只读连接
pub struct CatalogDb {
    conn: Connection,
}

impl CatalogDb {
    /// 以只读方式打开名录库。
    pub fn open(path: &Path) -> Result<Self, RecognizeError> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Self { conn })
    }

    /// 按**学名**直接解析（标签本身就是学名，不经过类别号映射表）。
    ///
    /// 全物种下查不到是常态（名录只有 5.6 万条动物，植物/真菌都不在里面），
    /// 返回 None 不是错误 —— 识别结果照样成立，只是没有名录主键与名录侧的中文名。
    /// 同名多行时优先取有中文名的那条。
    pub fn resolve_latin(&self, latin: &str) -> Option<TaxonMatch> {
        let mut stmt = match self.conn.prepare_cached(
            "SELECT id, cn_name, latin_name FROM animal_info \
             WHERE latin_name = ?1 \
             ORDER BY CASE WHEN cn_name IS NULL OR cn_name = '' THEN 1 ELSE 0 END \
             LIMIT 1",
        ) {
            Ok(stmt) => stmt,
            Err(e) => {
                tracing::warn!("[名录] 学名查询编译失败（schema 不符？）: {e}");
                return None;
            }
        };
        stmt.query_row(rusqlite::params![latin], |row| {
            let cn: Option<String> = row.get(1)?;
            Ok(TaxonMatch {
                taxon_id: Some(row.get(0)?),
                cn_name: cn.unwrap_or_default(),
                latin_name: row.get(2)?,
                cn_level: CnLevel::Species,
                ranks: vec![],
            })
        })
        .ok()
    }

    /// 按中文名精确反查拉丁学名（鸟种名录档案页将 `global.db` 物种中文名补全学名与科属用）。
    ///
    /// 空串/纯空白、表结构不符或未命中时安静返回 `None`；跳过 `latin_name` 为空的行。
    pub fn lookup_latin_by_cn(&self, cn_name: &str) -> Option<String> {
        let cn = cn_name.trim();
        if cn.is_empty() {
            return None;
        }
        let mut stmt = match self.conn.prepare_cached(
            "SELECT latin_name FROM animal_info \
             WHERE cn_name = ?1 AND latin_name IS NOT NULL AND latin_name != '' \
             ORDER BY id ASC \
             LIMIT 1",
        ) {
            Ok(stmt) => stmt,
            Err(e) => {
                tracing::warn!("[名录] 中文名反查学名编译失败（schema 不符？）: {e}");
                return None;
            }
        };
        stmt.query_row(rusqlite::params![cn], |row| row.get::<_, String>(0))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// 按中文名 / 学名模糊检索名录库（§6.4 校核手定物种用）。
    ///
    /// - 空串 / 纯空白 / `limit == 0` 返回空列表；
    /// - `limit` 硬上限 50；
    /// - 匹配中文名 substring 与学名（ASCII 大小写无关）前缀/substring，
    ///   排序优先级：精确匹配 > 前缀匹配 > 子串匹配 > 有中文名优先 > 中文名更短优先 > 学名字典序。
    pub fn search(&self, query: &str, limit: usize) -> Vec<TaxonMatch> {
        let q = query.trim();
        let cap = limit.min(50);
        if q.is_empty() || cap == 0 {
            return Vec::new();
        }
        let escaped = escape_like(q);
        let contains = format!("%{escaped}%");
        let prefix = format!("{escaped}%");

        let mut stmt = match self.conn.prepare_cached(
            "SELECT id, cn_name, latin_name FROM animal_info \
             WHERE cn_name LIKE ?1 ESCAPE '\\' OR latin_name LIKE ?1 ESCAPE '\\' \
             ORDER BY \
                 CASE \
                     WHEN cn_name = ?2 OR LOWER(latin_name) = LOWER(?2) THEN 0 \
                     WHEN cn_name LIKE ?3 ESCAPE '\\' OR latin_name LIKE ?3 ESCAPE '\\' THEN 1 \
                     ELSE 2 \
                 END, \
                 CASE WHEN cn_name IS NULL OR cn_name = '' THEN 1 ELSE 0 END, \
                 LENGTH(COALESCE(cn_name, '')), \
                 latin_name ASC \
             LIMIT ?4",
        ) {
            Ok(stmt) => stmt,
            Err(e) => {
                tracing::warn!("[名录] 模糊搜索编译失败（schema 不符？）: {e}");
                return Vec::new();
            }
        };

        let rows = match stmt.query_map(rusqlite::params![contains, q, prefix, cap as i64], |row| {
            let cn: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let latin: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
            let cn_level = if cn.is_empty() {
                CnLevel::Missing
            } else {
                CnLevel::Species
            };
            Ok(TaxonMatch {
                taxon_id: Some(row.get(0)?),
                cn_name: cn,
                latin_name: latin,
                cn_level,
                ranks: vec![],
            })
        }) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("[名录] 模糊搜索执行失败: {e}");
                return Vec::new();
            }
        };

        rows.filter_map(|r| r.ok()).collect()
    }
}

/// 转义 SQL LIKE 通配符（`\`, `%`, `_`），配合 `ESCAPE '\'` 避免用户输入把模式放宽。
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 创建与瘦身后的 bird_catalog 同构的测试小库
    fn create_test_db() -> (TempDir, CatalogDb) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("bird_catalog_test.db");
        let conn = Connection::open(&db_path).unwrap();

        conn.execute_batch(
            "CREATE TABLE animal_info (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                latin_name TEXT, cn_name TEXT
            );
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (1, 'Turdus merula', '乌鸫');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (2, 'Parus major', '大山雀');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (3, 'Fish Y', NULL);",
        )
        .unwrap();

        let db = CatalogDb {
            conn: Connection::open(&db_path).unwrap(),
        };
        (dir, db)
    }

    #[test]
    fn test_resolve_latin_species_and_miss() {
        let (_dir, db) = create_test_db();
        // 命中：名录里的种 → taxon_id + 名录侧中文名（BioCLIP 主路径）
        let m = db.resolve_latin("Turdus merula").expect("名录里应有乌鸫");
        assert_eq!(m.taxon_id, Some(1));
        assert_eq!(m.cn_name, "乌鸫");
        assert_eq!(m.cn_level, photo_domain::CnLevel::Species);
        assert!(m.ranks.is_empty(), "七级分类由标签路径补，名录不提供");
        // 未命中：全物种下植物/真菌不在本地名录 → None（不是错误）
        assert!(db.resolve_latin("Prunus mume").is_none());
        // 无中文名的行也能命中（中文名留空，交给标签路径的 zh_names 兜底）
        let fish = db.resolve_latin("Fish Y").expect("无中文名也可命中");
        assert_eq!(fish.taxon_id, Some(3));
        assert!(fish.cn_name.is_empty());
    }

    #[test]
    fn test_lookup_latin_by_cn_exact_miss_and_empty() {
        let (_dir, db) = create_test_db();
        assert_eq!(db.lookup_latin_by_cn("乌鸫").as_deref(), Some("Turdus merula"));
        assert_eq!(db.lookup_latin_by_cn("  大山雀  ").as_deref(), Some("Parus major"));
        assert_eq!(db.lookup_latin_by_cn("不存在鸟种"), None);
        assert_eq!(db.lookup_latin_by_cn(""), None);
        assert_eq!(db.lookup_latin_by_cn("   "), None);

        // 跳过空学名行，取到有效学名行
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE animal_info (id INTEGER PRIMARY KEY, latin_name TEXT, cn_name TEXT);
             INSERT INTO animal_info (id, latin_name, cn_name) VALUES (1, '', '普通翠鸟');
             INSERT INTO animal_info (id, latin_name, cn_name) VALUES (2, NULL, '普通翠鸟');
             INSERT INTO animal_info (id, latin_name, cn_name) VALUES (3, 'Alcedo atthis', '普通翠鸟');",
        )
        .unwrap();
        let mem = CatalogDb { conn };
        assert_eq!(mem.lookup_latin_by_cn("普通翠鸟").as_deref(), Some("Alcedo atthis"));
    }

    /// 内存 SQLite 构造丰富名录集，验证模糊搜索排序、学名大小写、通配符转义与上限 50
    fn create_in_memory_search_db() -> CatalogDb {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE animal_info (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                latin_name TEXT, cn_name TEXT
            );
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (1, 'Egretta garzetta', '白鹭');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (2, 'Ardea intermedia', '中白鹭');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (3, 'Egretta alba', '白鹭大亚种');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (4, 'Ardea alba', '大白鹭');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (5, 'Nycticorax nycticorax', '夜鹭');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (6, 'Turdus merula', '乌鸫');
            INSERT INTO animal_info (id, latin_name, cn_name) VALUES (7, 'Egretta sacra', NULL);",
        )
        .unwrap();
        CatalogDb { conn }
    }

    #[test]
    fn test_search_empty_and_zero_limit() {
        let db = create_in_memory_search_db();
        assert!(db.search("", 20).is_empty());
        assert!(db.search("   ", 20).is_empty());
        assert!(db.search("白鹭", 0).is_empty());
    }

    #[test]
    fn test_search_chinese_exact_prefix_substring_priority() {
        let db = create_in_memory_search_db();
        let hits = db.search("白鹭", 20);
        let names: Vec<&str> = hits.iter().map(|m| m.cn_name.as_str()).collect();
        // 精确「白鹭」排第 1；前缀「白鹭大亚种」排第 2；子串「大白鹭 / 中白鹭」排后
        assert_eq!(names.len(), 4);
        assert_eq!(names[0], "白鹭");
        assert_eq!(names[1], "白鹭大亚种");
        assert!(names[2..].contains(&"中白鹭"));
        assert!(names[2..].contains(&"大白鹭"));
        assert!(hits[0].ranks.is_empty());
        assert_eq!(hits[0].taxon_id, Some(1));
        assert_eq!(hits[0].cn_level, CnLevel::Species);
    }

    #[test]
    fn test_search_latin_case_insensitive_and_null_cn_name() {
        let db = create_in_memory_search_db();
        // 精确学名（大小写无关）排最前
        let exact = db.search("egretta garzetta", 10);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].cn_name, "白鹭");

        // 学名前缀命中 3 条，其中无中文名的排在有中文名之后且 cn_level = Missing
        let prefix = db.search("Egretta", 10);
        assert_eq!(prefix.len(), 3);
        let null_row = prefix.iter().find(|m| m.latin_name == "Egretta sacra").unwrap();
        assert!(null_row.cn_name.is_empty());
        assert_eq!(null_row.cn_level, CnLevel::Missing);
        assert_eq!(prefix.last().unwrap().latin_name, "Egretta sacra");

        // 学名 substring（种加词）也能搜到
        let sub = db.search("merula", 10);
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].cn_name, "乌鸫");
    }

    #[test]
    fn test_search_escapes_like_wildcards_and_caps_at_50() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE animal_info (id INTEGER PRIMARY KEY, latin_name TEXT, cn_name TEXT);",
        )
        .unwrap();
        for i in 1..=80 {
            conn.execute(
                "INSERT INTO animal_info (id, latin_name, cn_name) VALUES (?1, ?2, ?3)",
                rusqlite::params![i, format!("Aves sp{i:03}"), format!("测试鸟{i:03}")],
            )
            .unwrap();
        }
        let db = CatalogDb { conn };
        // 通配符不应把全表扫出来
        assert!(db.search("%", 20).is_empty());
        assert!(db.search("___", 20).is_empty());
        // limit 超出 50 仍被硬截断到 50
        let capped = db.search("测试鸟", 100);
        assert_eq!(capped.len(), 50);
        let limited = db.search("测试鸟", 7);
        assert_eq!(limited.len(), 7);
    }

    #[cfg(unix)]
    #[test]
    fn test_catalog_db_opens_and_queries_on_readonly_filesystem_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let ro_dir = dir.path().join("ro_data");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let db_path = ro_dir.join("bird_catalog.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode=DELETE;
                 CREATE TABLE animal_info (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     latin_name TEXT, cn_name TEXT
                 );
                 INSERT INTO animal_info (id, latin_name, cn_name) VALUES (1, 'Turdus merula', '乌鸫');",
            )
            .unwrap();
        }
        // 模拟 AppImage 只读 SquashFS（目录 0555、数据库文件 0444）
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let opened = CatalogDb::open(&db_path);
        // 先恢复权限再断言，保证 TempDir Drop 总能清理干净
        let _ = std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644));

        let db = opened.expect("只读目录下的 DELETE 模式名录库必须可只读打开");
        let hit = db.resolve_latin("Turdus merula").expect("应查到乌鸫");
        assert_eq!(hit.cn_name, "乌鸫");
        assert_eq!(db.search("乌鸫", 5).len(), 1);
    }
}
