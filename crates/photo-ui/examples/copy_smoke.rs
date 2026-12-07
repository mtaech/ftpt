//! 手动冒烟：方案 C「保存到电脑」端到端复制（无头，自建素材，**不需要模型**）。
//!
//! 跑法：
//!   XDG_CONFIG_HOME=/tmp/pt-copy-smoke xvfb-run -a \
//!     cargo run -p photo-ui --example copy_smoke
//! 全部通过退出码 0；失败退出码 1 并打印是哪一条失败。
//!
//! 走的就是 start_copy 使用的那条链路：photo_engine::copy::build_copy_plan +
//! execute_copy_plan（**真实落盘**），再用 photo_ui::state::engine_ops 的预览 /
//! 分类 / 计数函数收口，逐个断言：
//!   1) 落地文件与源**逐字节相同**
//!   2) 源目录文件一个都没少（源只读，绝不删/移）
//!   3) 目标同名且内容相同 → skipped（不重写、mtime 不变）
//!   4) 目标同名但内容不同 → 生成 _1 后缀，原目标字节不变
//!   5) pair_raw=true 时同名 RAW 一起复制、false 时不复制
//!   6) 保留原目录结构（源有子目录时目标也有对应子目录）
//!   7) 取消：取消位置位后 cancelled=true，已复制文件仍在、没有 .tmp 残留
//!   8) 完成态计数与引擎 CopyReport 一致（copied / skipped / failed）
//!
//! 注意：示例构建会带上 dev-dependencies 的 gpui leak-detection，正常析构会被判成
//! 「leaked handles」以 101 退出，所以断言完成后必须显式 std::process::exit(0)。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use photo_engine::copy;
use photo_ui::state::CopyOutcome;
use photo_ui::state::engine_ops::{
    copy_outcome_counts, copy_preview_counts, copy_results_from_report, copy_summary,
};

/// 确定性字节模式：同样入参产生同样内容（内容不同 → 逐字节比对才有意义）。
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u32 * 31 + seed as u32 * 17) % 251) as u8)
        .collect()
}

/// 写文件（自动建父目录）。
fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("建素材目录失败");
    }
    std::fs::write(path, bytes).expect("写素材失败");
}

/// 递归快照：相对路径 + 字节数（用于断言源目录一个文件都没少）。
fn snapshot(root: &Path) -> Vec<(String, u64)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if let Ok(meta) = std::fs::metadata(&path) {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .to_string();
                out.push((rel, meta.len()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// 找出目标目录里残留的复制临时文件（.pt-copy-*.tmp）。
fn temp_residue(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with(".pt-copy-") || name.ends_with(".tmp") {
                out.push(path.to_string_lossy().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}

fn main() {
    // 必须在 GPUI 启动前：把后端钉在 X11（本冒烟不建窗口，但按要求保留，防以后加 UI 断言）
    photo_ui::app::prepare_headless_smoke();

    let base = std::env::temp_dir().join(format!("pt-copy-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let src = base.join("src");
    let dest_plain = base.join("dest_plain");
    let dest_noraw = base.join("dest_noraw");
    let dest_skip = base.join("dest_skip");
    let dest_conflict = base.join("dest_conflict");
    let dest_cancel = base.join("dest_cancel");
    let src_mixed = base.join("mixed");
    let dest_mixed = base.join("dest_mixed");
    for dir in [&src, &src_mixed] {
        std::fs::create_dir_all(dir).expect("建素材目录失败");
    }

    // 素材：几张假 JPEG（几十字节）+ 一个同名 RAW + 一个子目录里的照片
    let jpg1 = src.join("IMG_0001.JPG");
    let raw1 = src.join("IMG_0001.CR3");
    let jpg2 = src.join("IMG_0002.JPG");
    let jpg3 = src.join("IMG_0003.JPG");
    let nested = src.join("sub").join("NESTED.JPG");
    write_file(&jpg1, &pattern(64, 1));
    write_file(&raw1, &pattern(80, 2));
    write_file(&jpg2, &pattern(72, 3));
    write_file(&jpg3, &pattern(96, 4));
    write_file(&nested, &pattern(48, 5));
    let src_before = snapshot(&src);

    let mut failures = 0usize;
    macro_rules! check {
        ($name:expr, $cond:expr) => {
            if $cond {
                println!("OK: {}", $name);
            } else {
                eprintln!("FAIL: {}", $name);
                failures += 1;
            }
        };
    }

    // ── 1/2/5/6/8：一次正常复制（含配对 RAW 与子目录）────────────────────────
    {
        let entries: Vec<(PathBuf, Option<i64>)> = vec![
            (jpg1.clone(), None),
            (jpg2.clone(), None),
            (jpg3.clone(), None),
            (nested.clone(), None),
        ];
        let paths: Vec<PathBuf> = entries.iter().map(|(p, _)| p.clone()).collect();
        // 预览：4 张主照片，jpg1 配对出 raw1 → 5 个文件
        let preview = copy_preview_counts(&paths, &src, Some(&dest_plain), true);
        check!(
            format!("预览文件数含配对 RAW（{}）", preview.files),
            preview.files == 5
        );
        check!(
            format!("预览字节数 = 源字节合计（{}）", preview.bytes),
            preview.bytes == 64 + 80 + 72 + 96 + 48
        );

        let options = copy::CopyOptions {
            dest_root: dest_plain.clone(),
            pair_raw: true,
        };
        let plan = copy::build_copy_plan(&entries, &src, &options).expect("构建复制计划");
        let cancel = AtomicBool::new(false);
        let report = copy::execute_copy_plan(&plan, &cancel, |_| {});

        check!(
            format!(
                "复制完成：copied={} failed={}",
                report.copied.len(),
                report.failed.len()
            ),
            report.copied.len() == 5 && report.failed.is_empty() && report.skipped.is_empty()
        );
        let results = copy_results_from_report(&plan, &report);
        check!(
            format!(
                "完成态计数与 report 一致 {:?}",
                copy_outcome_counts(&results)
            ),
            copy_outcome_counts(&results) == (5, 0, 0)
        );
        check!(
            format!("完成态文案：{}", copy_summary(5, 0, 0, false)),
            copy_summary(5, 0, 0, false) == "复制完成：成功 5，跳过 0，失败 0"
        );

        // 1) 逐字节相同
        let copied1 = std::fs::read(dest_plain.join("IMG_0001.JPG")).expect("读落地 jpg1");
        check!(
            "落地 JPEG 与源逐字节相同",
            copied1 == std::fs::read(&jpg1).expect("读源 jpg1")
        );
        // 5) 配对 RAW 一起复制
        let copied_raw = std::fs::read(dest_plain.join("IMG_0001.CR3")).expect("读落地 CR3");
        check!(
            "pair_raw=true 时同名 RAW 一起复制且逐字节相同",
            copied_raw == std::fs::read(&raw1).expect("读源 CR3")
        );
        // 6) 保留原目录结构
        check!(
            "保留原目录结构（sub/NESTED.JPG）",
            dest_plain.join("sub").join("NESTED.JPG").is_file()
        );
        // 2) 源一个都没少
        check!(
            format!("源目录文件一个都没少（{} 个）", src_before.len()),
            snapshot(&src) == src_before
        );
        check!("复制后无 .tmp 残留", temp_residue(&dest_plain).is_empty());
    }

    // ── 5 反例：pair_raw=false 不复制 RAW ───────────────────────────────────
    {
        let entries: Vec<(PathBuf, Option<i64>)> = vec![(jpg1.clone(), None)];
        let options = copy::CopyOptions {
            dest_root: dest_noraw.clone(),
            pair_raw: false,
        };
        let plan = copy::build_copy_plan(&entries, &src, &options).expect("构建计划（不配对）");
        let cancel = AtomicBool::new(false);
        let report = copy::execute_copy_plan(&plan, &cancel, |_| {});
        check!(
            format!(
                "pair_raw=false 计划只 1 个条目（实际 {}）",
                plan.items.len()
            ),
            plan.items.len() == 1 && report.copied.len() == 1
        );
        check!(
            "pair_raw=false 时不复制同名 RAW",
            !dest_noraw.join("IMG_0001.CR3").exists()
        );
    }

    // ── 3：目标同名且内容相同 → skipped，不改目标 mtime ─────────────────────
    {
        std::fs::create_dir_all(&dest_skip).expect("建目标目录");
        let target = dest_skip.join("IMG_0002.JPG");
        write_file(&target, &std::fs::read(&jpg2).expect("读源 jpg2"));
        let mtime_before = std::fs::metadata(&target)
            .expect("stat 目标")
            .modified()
            .expect("mtime");

        let entries: Vec<(PathBuf, Option<i64>)> = vec![(jpg2.clone(), None)];
        let preview = copy_preview_counts(&[jpg2.clone()], &src, Some(&dest_skip), false);
        check!(
            format!(
                "预览：同名同内容计入 skipped_same（{}）",
                preview.skipped_same
            ),
            preview.skipped_same == 1 && preview.conflicts == 0
        );
        let options = copy::CopyOptions {
            dest_root: dest_skip.clone(),
            pair_raw: false,
        };
        let plan = copy::build_copy_plan(&entries, &src, &options).expect("构建计划（跳过）");
        let cancel = AtomicBool::new(false);
        let report = copy::execute_copy_plan(&plan, &cancel, |_| {});
        let results = copy_results_from_report(&plan, &report);
        check!(
            format!(
                "同名同内容报告 skipped（copied={} skipped={}）",
                report.copied.len(),
                report.skipped.len()
            ),
            report.copied.is_empty() && report.skipped.len() == 1
        );
        check!(
            "分类为 Skipped 而不是 Copied",
            matches!(results.as_slice(), [(_, CopyOutcome::Skipped(_))])
        );
        check!(
            format!("完成态计数（跳过 1）{:?}", copy_outcome_counts(&results)),
            copy_outcome_counts(&results) == (0, 1, 0)
        );
        let mtime_after = std::fs::metadata(&target)
            .expect("stat 目标")
            .modified()
            .expect("mtime");
        check!("跳过时目标 mtime 不变", mtime_before == mtime_after);
        check!(
            "跳过时目标内容不变（字节相同）",
            std::fs::read(&target).expect("读目标") == std::fs::read(&jpg2).expect("读源")
        );
        check!("跳过时不产生额外文件", snapshot(&dest_skip).len() == 1);
    }

    // ── 4：目标同名但内容不同 → 生成 _1，原目标不变 ─────────────────────────
    {
        std::fs::create_dir_all(&dest_conflict).expect("建目标目录");
        let target = dest_conflict.join("IMG_0003.JPG");
        let original = pattern(33, 200); // 与源不同长度、不同内容
        write_file(&target, &original);

        let entries: Vec<(PathBuf, Option<i64>)> = vec![(jpg3.clone(), None)];
        let preview = copy_preview_counts(&[jpg3.clone()], &src, Some(&dest_conflict), false);
        check!(
            format!("预览：同名不同内容计入 conflicts（{}）", preview.conflicts),
            preview.conflicts == 1 && preview.skipped_same == 0
        );
        let options = copy::CopyOptions {
            dest_root: dest_conflict.clone(),
            pair_raw: false,
        };
        let plan = copy::build_copy_plan(&entries, &src, &options).expect("构建计划（冲突）");
        let cancel = AtomicBool::new(false);
        let report = copy::execute_copy_plan(&plan, &cancel, |_| {});
        check!(
            format!("冲突时另存为 _1（copied={:?}）", report.copied),
            report.copied == vec![dest_conflict.join("IMG_0003_1.JPG")]
        );
        check!(
            "原目标文件字节不变",
            std::fs::read(&target).expect("读原目标") == original
        );
        check!(
            "_1 后缀文件与源逐字节相同",
            std::fs::read(dest_conflict.join("IMG_0003_1.JPG")).expect("读 _1")
                == std::fs::read(&jpg3).expect("读源 jpg3")
        );
        let results = copy_results_from_report(&plan, &report);
        check!(
            "冲突另存仍算 Copied（不是 Failed）",
            matches!(results.as_slice(), [(_, CopyOutcome::Copied(_))])
        );
    }

    // ── 7：取消 → cancelled=true、已复制保留、无 .tmp 残留 ──────────────────
    {
        let entries: Vec<(PathBuf, Option<i64>)> = vec![(jpg1.clone(), None), (jpg2.clone(), None)];
        let options = copy::CopyOptions {
            dest_root: dest_cancel.clone(),
            pair_raw: false,
        };
        let plan = copy::build_copy_plan(&entries, &src, &options).expect("构建计划（取消）");
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_in_progress = cancel.clone();
        // 第一条处理完就把取消位置位：第二条在入口处被拦下
        let report = copy::execute_copy_plan(&plan, &cancel, |progress| {
            if progress.done >= 1 {
                cancel_in_progress.store(true, Ordering::Relaxed);
            }
        });
        check!(
            format!("取消位后 cancelled=true（copied={}）", report.copied.len()),
            report.cancelled && report.copied.len() == 1
        );
        check!(
            "已复制的文件仍在且逐字节相同",
            std::fs::read(dest_cancel.join("IMG_0001.JPG")).expect("读已复制文件")
                == std::fs::read(&jpg1).expect("读源 jpg1")
        );
        check!(
            "取消后没有 .tmp 残留",
            temp_residue(&dest_cancel).is_empty()
        );
        let results = copy_results_from_report(&plan, &report);
        check!(
            format!(
                "取消后计数（成功 1、未处理的条目无结果）{:?}",
                copy_outcome_counts(&results)
            ),
            copy_outcome_counts(&results) == (1, 0, 0)
        );
        check!(
            format!("取消文案不落进「完成」：{}", copy_summary(1, 0, 0, true)),
            copy_summary(1, 0, 0, true).contains("已取消")
        );
    }

    // ── 8 混合：成功 1 + 跳过 1 + 失败 1，计数与 report 完全一致 ─────────────
    {
        let m1 = src_mixed.join("M1.JPG");
        let m2 = src_mixed.join("M2.JPG");
        let m3 = src_mixed.join("M3.JPG");
        write_file(&m1, &pattern(40, 10));
        write_file(&m2, &pattern(56, 11));
        write_file(&m3, &pattern(64, 12));
        std::fs::create_dir_all(&dest_mixed).expect("建目标目录");
        // M2 目标同名同内容 → 跳过
        write_file(&dest_mixed.join("M2.JPG"), &pattern(56, 11));

        let entries: Vec<(PathBuf, Option<i64>)> =
            vec![(m1.clone(), None), (m2.clone(), None), (m3.clone(), None)];
        let preview = copy_preview_counts(
            &[m1.clone(), m2.clone(), m3.clone()],
            &src_mixed,
            Some(&dest_mixed),
            false,
        );
        check!(
            format!("混合预览：跳过 1、冲突 0（{:?}）", preview),
            preview.skipped_same == 1 && preview.conflicts == 0
        );
        let options = copy::CopyOptions {
            dest_root: dest_mixed.clone(),
            pair_raw: false,
        };
        let plan = copy::build_copy_plan(&entries, &src_mixed, &options).expect("构建计划（混合）");
        // 计划建好后删掉 M3：模拟「构建计划到执行之间源文件消失」→ 记为失败
        std::fs::remove_file(&m3).expect("删掉 M3 制造失败");
        let cancel = AtomicBool::new(false);
        let report = copy::execute_copy_plan(&plan, &cancel, |_| {});

        check!(
            format!(
                "report 三态：copied={} skipped={} failed={}",
                report.copied.len(),
                report.skipped.len(),
                report.failed.len()
            ),
            report.copied.len() == 1 && report.skipped.len() == 1 && report.failed.len() == 1
        );
        let results = copy_results_from_report(&plan, &report);
        let (copied, skipped, failed) = copy_outcome_counts(&results);
        check!(
            format!("完成态计数与 report 一致（{copied}/{skipped}/{failed}）"),
            (copied, skipped, failed)
                == (
                    report.copied.len(),
                    report.skipped.len(),
                    report.failed.len()
                )
                && (copied, skipped, failed) == (1, 1, 1)
        );
        check!(
            format!(
                "混合完成文案：{}",
                copy_summary(copied, skipped, failed, false)
            ),
            copy_summary(copied, skipped, failed, false) == "复制完成：成功 1，跳过 1，失败 1"
        );
        check!("混合复制无 .tmp 残留", temp_residue(&dest_mixed).is_empty());
    }

    // 收尾：源目录再确认一次（混合场景删的是另一个临时素材目录，不是 src）
    check!(
        format!("全程结束后源目录仍一个不少（{} 个）", src_before.len()),
        snapshot(&src) == src_before
    );

    // 清理临时目录（尽力而为）
    let _ = std::fs::remove_dir_all(&base);

    if failures == 0 {
        println!("ALL PASS");
        std::process::exit(0);
    } else {
        eprintln!("{failures} 项失败");
        std::process::exit(1);
    }
}
