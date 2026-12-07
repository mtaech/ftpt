//! 命名与子目录模板渲染（导出预设 / 批量重命名 / 导入组织规则）。
//!
//! 文件名占位符：`{name}` 原名(无扩展)、`{species}` 鸟种名(无则空)、`{date}` 拍摄日期
//! YYYYMMDD、`{date_dash}` YYYY-MM-DD、`{year}`/`{month}`/`{day}`、`{time}` HHMMSS、
//! `{seq}` 序号(补零 3 位) 或 `{seq:N}`(自定义 1–8 位)、`{camera}` 相机型号。
//! 未知占位符原样保留；渲染结果做文件名清洗（去除 `/ \ : * ? " < > |` 与控制字符，
//! 连续空白折叠，拦截 Windows 保留设备名并限制长度）；模板渲染后为空 → fallback 原名。
//!
//! 全同步纯函数模块，无 IO、无外部依赖。

use std::path::{Component, Path, PathBuf};

/// 单段文件名安全字节上限（给 `_999` 后缀与扩展名留出余量，不超过文件系统 255 字节上限）。
const MAX_FILENAME_BYTES: usize = 180;

/// 导入目标子目录组织规则。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum SubdirRule {
    /// 保留源目录相对路径（默认）
    #[default]
    PreserveSource,
    /// 平铺到目标根目录
    Flat,
    /// 按拍摄日期组织：`YYYY/YYYY-MM-DD`
    ByDateY_Ymd,
    /// 按拍摄日期组织：`YYYY/MM/DD`
    ByDateYmd,
    /// 按拍摄日期组织：`YYYY-MM-DD`
    ByDateFlat,
}

impl SubdirRule {
    pub const ALL: [Self; 5] = [
        Self::PreserveSource,
        Self::Flat,
        Self::ByDateY_Ymd,
        Self::ByDateYmd,
        Self::ByDateFlat,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::PreserveSource => "preserve",
            Self::Flat => "flat",
            Self::ByDateY_Ymd => "date_y_ymd",
            Self::ByDateYmd => "date_ymd",
            Self::ByDateFlat => "date_flat",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PreserveSource => "保留原目录结构",
            Self::Flat => "平铺到目标根目录",
            Self::ByDateY_Ymd => "按日期（YYYY/YYYY-MM-DD）",
            Self::ByDateYmd => "按日期（YYYY/MM/DD）",
            Self::ByDateFlat => "按日期（YYYY-MM-DD）",
        }
    }
}

/// 命名模板渲染上下文（单条拍摄的元数据 + 序号）
#[derive(Debug, Clone, Default)]
pub struct NameTemplateContext {
    /// 原名（无扩展名）
    pub name: String,
    /// 鸟种名（识别确认后；未识别/无记录时为空串）
    pub species: Option<String>,
    /// 拍摄日期（EXIF `date_time_original` 原文，渲染时可拆分日期/时间各分量）
    pub date: Option<String>,
    /// 相机型号（EXIF model）
    pub camera: Option<String>,
    /// 序号（起始可配，默认补零 3 位）
    pub seq: u32,
}

/// 从 `date` 字符串解析出的日期时间分量。
struct DateTimeParts<'a> {
    year: &'a str,
    month: &'a str,
    day: &'a str,
    time: Option<String>,
}

/// 解析 EXIF / ISO 日期时间字符串（`YYYY[:/-]MM[:/-]DD([ T]HH[:.]MM[:.]SS)?`）。
fn parse_date_time_parts(date: Option<&str>) -> Option<DateTimeParts<'_>> {
    let s = date?.trim();
    let b = s.as_bytes();
    if s.len() < 10 || !b[..10].iter().all(|c| c.is_ascii()) {
        return None;
    }
    let year = &s[..4];
    let month = &s[5..7];
    let day = &s[8..10];
    let sep_ok = matches!(b[4], b':' | b'-' | b'/') && matches!(b[7], b':' | b'-' | b'/');
    if !(sep_ok
        && year.bytes().all(|c| c.is_ascii_digit())
        && month.bytes().all(|c| c.is_ascii_digit())
        && day.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let time = if s.len() >= 19
        && b[10..19].iter().all(|c| c.is_ascii())
        && matches!(b[10], b' ' | b'T' | b't')
        && matches!(b[13], b':' | b'-')
        && matches!(b[16], b':' | b'-')
        && b[11..13].iter().all(|c| c.is_ascii_digit())
        && b[14..16].iter().all(|c| c.is_ascii_digit())
        && b[17..19].iter().all(|c| c.is_ascii_digit())
    {
        Some(format!("{}{}{}", &s[11..13], &s[14..16], &s[17..19]))
    } else {
        None
    };
    Some(DateTimeParts {
        year,
        month,
        day,
        time,
    })
}

/// 解析 `{seq:N}` 占位符的补零宽度（1..=8）；非该形式返回 `None`。
fn parse_seq_width(key: &str) -> Option<usize> {
    let rest = key.strip_prefix("seq:")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let width: usize = rest.parse().ok()?;
    (1..=8).contains(&width).then_some(width)
}

/// 校验导入文件命名模板：不允许空模板，不允许未闭合或多余花括号，不允许不支持的占位符。
pub fn validate_import_template(template: &str) -> Result<(), String> {
    if template.trim().is_empty() {
        return Err("命名模板不能为空".into());
    }
    let mut rest = template;
    while let Some(pos) = rest.find('{') {
        if rest[..pos].contains('}') {
            return Err("命名模板包含多余的右花括号".into());
        }
        let after = &rest[pos + 1..];
        let Some(end) = after.find('}') else {
            return Err("命名模板包含未闭合的花括号".into());
        };
        let key = &after[..end];
        let valid = matches!(
            key,
            "name" | "seq" | "date" | "date_dash" | "year" | "month" | "day" | "time" | "camera"
        ) || parse_seq_width(key).is_some();
        if !valid {
            return Err(format!(
                "命名模板不支持 {{{key}}}（支持 {{name}}、{{seq}}、{{seq:N}}、{{date}}、{{date_dash}}、{{year}}、{{month}}、{{day}}、{{time}}、{{camera}}）"
            ));
        }
        rest = &after[end + 1..];
    }
    if rest.contains('}') {
        return Err("命名模板包含多余的右花括号".into());
    }
    Ok(())
}

/// 按子目录规则计算相对目标根的子目录路径（纯相对路径，绝不含 `..`、盘符或 Windows 保留名）。
pub fn render_subdir_path(rule: SubdirRule, source_rel_dir: &Path, date: Option<&str>) -> PathBuf {
    match rule {
        SubdirRule::Flat => PathBuf::new(),
        SubdirRule::PreserveSource => {
            let mut out = PathBuf::new();
            for comp in source_rel_dir.components() {
                if let Component::Normal(seg) = comp {
                    let clean = sanitize_filename(&seg.to_string_lossy());
                    if !clean.is_empty() && clean != "." && clean != ".." {
                        out.push(clean);
                    }
                }
            }
            out
        }
        SubdirRule::ByDateY_Ymd | SubdirRule::ByDateYmd | SubdirRule::ByDateFlat => {
            let Some(parts) = parse_date_time_parts(date) else {
                return PathBuf::from("未知日期");
            };
            match rule {
                SubdirRule::ByDateY_Ymd => PathBuf::from(parts.year)
                    .join(format!("{}-{}-{}", parts.year, parts.month, parts.day)),
                SubdirRule::ByDateYmd => PathBuf::from(parts.year)
                    .join(parts.month)
                    .join(parts.day),
                SubdirRule::ByDateFlat => {
                    PathBuf::from(format!("{}-{}-{}", parts.year, parts.month, parts.day))
                }
                _ => unreachable!(),
            }
        }
    }
}

/// 渲染命名模板。结果作为文件基名（不含扩展名），由调用方拼接扩展名。
///
/// - 占位符逐字替换；`{seq}` 补零 3 位，`{seq:N}` 补零 N 位（1–8）
/// - 未知占位符（如 `{foo}`）原样保留（含花括号）
/// - 未闭合的 `{` 按字面输出
/// - 结果经 [`sanitize_filename`] 清洗；清洗后为空 → 返回 `sanitize_filename(&ctx.name)` 兜底
pub fn render_name_template(template: &str, ctx: &NameTemplateContext) -> String {
    let dt = parse_date_time_parts(ctx.date.as_deref());
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(pos) = rest.find('{') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        match after.find('}') {
            Some(end) => {
                let key = &after[..end];
                match key {
                    "name" => out.push_str(&ctx.name),
                    "species" => out.push_str(ctx.species.as_deref().unwrap_or("")),
                    "date" => {
                        if let Some(p) = &dt {
                            out.push_str(p.year);
                            out.push_str(p.month);
                            out.push_str(p.day);
                        }
                    }
                    "date_dash" => {
                        if let Some(p) = &dt {
                            out.push_str(p.year);
                            out.push('-');
                            out.push_str(p.month);
                            out.push('-');
                            out.push_str(p.day);
                        }
                    }
                    "year" => {
                        if let Some(p) = &dt {
                            out.push_str(p.year);
                        }
                    }
                    "month" => {
                        if let Some(p) = &dt {
                            out.push_str(p.month);
                        }
                    }
                    "day" => {
                        if let Some(p) = &dt {
                            out.push_str(p.day);
                        }
                    }
                    "time" => {
                        if let Some(t) = dt.as_ref().and_then(|p| p.time.as_deref()) {
                            out.push_str(t);
                        }
                    }
                    "camera" => out.push_str(ctx.camera.as_deref().unwrap_or("")),
                    "seq" => out.push_str(&format!("{:03}", ctx.seq)),
                    _ if parse_seq_width(key).is_some() => {
                        let width = parse_seq_width(key).unwrap();
                        out.push_str(&format!("{:0width$}", ctx.seq));
                    }
                    // 未知占位符：原样保留（含花括号），避免吞掉用户自写文本
                    _ => {
                        out.push('{');
                        out.push_str(key);
                        out.push('}');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                // 无闭合花括号：`{` 连同其后文本按字面输出
                out.push('{');
                out.push_str(after);
                rest = "";
            }
        }
    }
    out.push_str(rest);

    let cleaned = sanitize_filename(&out);
    if cleaned.is_empty() {
        let fallback = sanitize_filename(&ctx.name);
        if fallback.is_empty() {
            "photo".to_string()
        } else {
            fallback
        }
    } else {
        cleaned
    }
}

/// 判定首段主干是否为 Windows 保留设备名（不区分大小写，忽略首段尾部空格：`CON/PRN/AUX/NUL/COM1-9/LPT1-9`）。
fn is_windows_reserved_head(head: &str) -> bool {
    let trimmed = head.trim_end();
    if trimmed.is_empty() || trimmed.len() > 4 || !trimmed.is_ascii() {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    if let Some(d) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    {
        return d.len() == 1 && matches!(d.as_bytes()[0], b'1'..=b'9');
    }
    false
}

/// 若文件名首段命中 Windows 保留设备名，在首个 `.` 之前（或无 `.` 时末尾）插入 `_` 使其首段合法。
/// 例如：`CON` → `CON_`、`CON.jpg` → `CON_.jpg`、`LPT9.extra` → `LPT9_.extra`、`CON .extra` → `CON_.extra`。
fn defang_windows_reserved_name(name: &mut String) {
    let dot_pos = name.find('.');
    let head = match dot_pos {
        Some(pos) => &name[..pos],
        None => name.as_str(),
    };
    if !is_windows_reserved_head(head) {
        return;
    }
    match dot_pos {
        Some(pos) => {
            let trimmed_head = head.trim_end().to_string();
            let rest = name[pos..].to_string();
            name.clear();
            name.push_str(&trimmed_head);
            name.push('_');
            name.push_str(&rest);
        }
        None => {
            name.push('_');
        }
    }
}

/// 按 UTF-8 字符边界截断到不超过 `max_bytes` 字节。
fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 文件名清洗：去除 `/ \ : * ? " < > |` 与控制字符，连续空白折叠为单个空格，
/// 去首尾空白/尾部句点，按字节上限安全截断，并拦截 Windows 保留设备名。
pub fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_space = false;
    for c in name.chars() {
        if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            continue;
        }
        if c.is_whitespace() {
            // 折叠连续空白（\t/\n/\r 等也归入此支，先于控制字符判断）；
            // 首部空白不写入（out 为空时跳过）
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
            continue;
        }
        if c.is_control() {
            // 其余控制字符（非空白类）直接丢弃
            continue;
        }
        prev_space = false;
        out.push(c);
    }
    if out.len() > MAX_FILENAME_BYTES {
        out.truncate(truncate_utf8_bytes(&out, MAX_FILENAME_BYTES).len());
    }
    // 去尾部空白与句点（Windows 保留名/结尾点会令文件系统操作失败）
    while out.ends_with(' ') || out.ends_with('.') {
        out.pop();
    }
    defang_windows_reserved_name(&mut out);
    if out.len() > MAX_FILENAME_BYTES {
        out.truncate(truncate_utf8_bytes(&out, MAX_FILENAME_BYTES).len());
        while out.ends_with(' ') || out.ends_with('.') {
            out.pop();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(name: &str) -> NameTemplateContext {
        NameTemplateContext {
            name: name.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn test_render_all_placeholders() {
        let c = NameTemplateContext {
            name: "DSC_0001".into(),
            species: Some("北红尾鸲".into()),
            date: Some("2024:05:12 10:30:00".into()),
            camera: Some("NIKON Z9".into()),
            seq: 7,
        };
        assert_eq!(
            render_name_template("{name}_{species}_{date}_{seq}_{camera}", &c),
            "DSC_0001_北红尾鸲_20240512_007_NIKON Z9"
        );
    }

    #[test]
    fn test_missing_fields_render_empty() {
        let c = ctx("IMG_001");
        // 缺失字段渲染为空串；模板整体非空（保留分隔符与 seq），不触发 fallback
        assert_eq!(
            render_name_template("{species}-{date}-{camera}-{seq}", &c),
            "---000"
        );
    }

    #[test]
    fn test_unknown_placeholder_preserved() {
        let c = ctx("IMG_001");
        assert_eq!(render_name_template("a{foo}b", &c), "a{foo}b");
        // 未闭合花括号按字面输出
        assert_eq!(render_name_template("a{b", &c), "a{b");
    }

    #[test]
    fn test_seq_zero_padded() {
        let c = ctx("IMG");
        assert_eq!(render_name_template("{seq}", &c), "000");
        let mut c2 = ctx("IMG");
        c2.seq = 42;
        assert_eq!(render_name_template("{seq}", &c2), "042");
        let mut c3 = ctx("IMG");
        c3.seq = 1234;
        assert_eq!(render_name_template("{seq}", &c3), "1234");
    }

    #[test]
    fn test_illegal_chars_sanitized() {
        let c = ctx("IMG_001");
        assert_eq!(
            render_name_template("a/b\\c:d*e?f\"g<h>i|j", &c),
            "abcdefghij"
        );
    }

    #[test]
    fn test_whitespace_collapsed_and_trimmed() {
        let c = ctx("IMG_001");
        assert_eq!(render_name_template("  a   b\t\tc\n ", &c), "a b c");
        assert_eq!(render_name_template("  a  ", &c), "a");
    }

    #[test]
    fn test_trailing_dot_stripped() {
        let c = ctx("IMG_001");
        assert_eq!(render_name_template("{name}.", &c), "IMG_001");
    }

    #[test]
    fn test_empty_result_falls_back_to_original_name() {
        // 模板只含非法字符/空白 → 清洗后为空 → 原名兜底
        let c = ctx("IMG_001");
        assert_eq!(render_name_template(":::   ", &c), "IMG_001");
        assert_eq!(render_name_template("", &c), "IMG_001");
    }

    #[test]
    fn test_date_formats() {
        let c = ctx("IMG");
        let mut iso = c.clone();
        iso.date = Some("2023-11-08T09:15:00".into());
        assert_eq!(render_name_template("{date}", &iso), "20231108");
        let mut slash = c.clone();
        slash.date = Some("2023/11/08 09:15".into());
        assert_eq!(render_name_template("{date}", &slash), "20231108");
        // 格式不符 → 渲染为空 → 整模板为空 → fallback 原名（乱码不写进文件名）
        let mut bad = c.clone();
        bad.date = Some("昨天拍的".into());
        assert_eq!(render_name_template("{date}", &bad), "IMG");
    }

    #[test]
    fn test_species_none_vs_some() {
        let mut c = ctx("IMG");
        // 模板只含 {species} 且缺失 → 渲染为空 → fallback 原名
        assert_eq!(render_name_template("{species}", &c), "IMG");
        c.species = Some("白鹭".into());
        assert_eq!(render_name_template("{species}", &c), "白鹭");
    }

    #[test]
    fn test_extended_date_time_and_seq_width_placeholders() {
        let c = NameTemplateContext {
            name: "DSC_0001".into(),
            species: None,
            date: Some("2026:10:15 08:09:42".into()),
            camera: Some("NIKON Z8".into()),
            seq: 12,
        };
        assert_eq!(
            render_name_template("{year}-{month}-{day}_{date_dash}_{time}_{seq:4}_{camera}", &c),
            "2026-10-15_2026-10-15_080942_0012_NIKON Z8"
        );
        assert_eq!(render_name_template("{seq:6}", &c), "000012");
        // 超范围宽度不被替换，冒号随后被文件名清洗移除
        assert_eq!(render_name_template("{seq:0}_{seq:9}", &c), "{seq0}_{seq9}");
    }

    #[test]
    fn test_windows_reserved_names_and_length_cap() {
        assert_eq!(sanitize_filename("CON"), "CON_");
        assert_eq!(sanitize_filename("nul"), "nul_");
        assert_eq!(sanitize_filename("Com1"), "Com1_");
        assert_eq!(sanitize_filename("CON.jpg"), "CON_.jpg");
        assert_eq!(sanitize_filename("LPT9.extra"), "LPT9_.extra");
        assert_eq!(sanitize_filename("CON .extra"), "CON_.extra");
        assert_eq!(sanitize_filename("COM0"), "COM0"); // COM0 不是保留名
        // 清洗后首段不再是 Windows 保留名
        for raw in ["CON.jpg", "LPT9.extra", "CON .extra", "aux.2026"] {
            let cleaned = sanitize_filename(raw);
            let head = cleaned.split('.').next().unwrap_or(&cleaned);
            assert!(!is_windows_reserved_head(head), "{raw} -> {cleaned} 首段仍为保留名");
        }

        let long_cn = "白头鹎".repeat(40); // 360 字节
        let cleaned = sanitize_filename(&long_cn);
        assert!(cleaned.len() <= MAX_FILENAME_BYTES);
        assert!(cleaned.is_char_boundary(cleaned.len()));
    }

    #[test]
    fn test_render_subdir_path_rules() {
        let src = Path::new("DCIM/100CANON");
        let dt = Some("2026:05:12 09:30:00");
        assert_eq!(render_subdir_path(SubdirRule::Flat, src, dt), PathBuf::new());
        assert_eq!(
            render_subdir_path(SubdirRule::PreserveSource, src, dt),
            PathBuf::from("DCIM/100CANON")
        );
        assert_eq!(
            render_subdir_path(SubdirRule::ByDateY_Ymd, src, dt),
            PathBuf::from("2026/2026-05-12")
        );
        assert_eq!(
            render_subdir_path(SubdirRule::ByDateYmd, src, dt),
            PathBuf::from("2026/05/12")
        );
        assert_eq!(
            render_subdir_path(SubdirRule::ByDateFlat, src, dt),
            PathBuf::from("2026-05-12")
        );
        // 无日期 → 未知日期
        assert_eq!(
            render_subdir_path(SubdirRule::ByDateY_Ymd, src, None),
            PathBuf::from("未知日期")
        );
        // 含遍历或保留名的源路径被清洗
        assert_eq!(
            render_subdir_path(SubdirRule::PreserveSource, Path::new("../CON/sub"), dt),
            PathBuf::from("CON_/sub")
        );
    }

    #[test]
    fn test_validate_import_template() {
        assert!(validate_import_template("{date}_{name}_{seq:4}_{camera}").is_ok());
        assert!(validate_import_template("{year}{month}{day}_{time}_{date_dash}").is_ok());
        assert!(validate_import_template("   ").is_err());
        assert!(validate_import_template("{unknown}").is_err());
        assert!(validate_import_template("{name").is_err());
        assert!(validate_import_template("name}").is_err());
        assert!(validate_import_template("a}b{name}").is_err());
        assert!(validate_import_template("{seq:9}").is_err());
    }
}
