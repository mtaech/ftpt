//! 识别评测 CLI：清单和报告均显式指定；只读图片/资产，不写 FolderDb/global.db。
//! recognition_eval <manifest.json> <report.json> [--data-root ROOT] [--region 省] [--compare-region 省] [--replay predictions.json]
use photo_domain::{Capture, ImageFormat, Recognition, SourceFile};
use photo_recognize::Recognizer;
use photo_recognize::evaluation::{
    EvaluationError, EvaluationManifest, EvaluationRow, evaluate_result, summarize,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Default)]
struct Options {
    manifest: PathBuf,
    output: PathBuf,
    data_root: PathBuf,
    region: String,
    compare: Option<String>,
    replay: Option<PathBuf>,
}
fn options() -> Result<Options, String> {
    let mut args = std::env::args_os().skip(1);
    let manifest = args.next().ok_or("缺少清单路径")?;
    let output = args.next().ok_or("缺少报告路径")?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut options = Options {
        manifest: manifest.into(),
        output: output.into(),
        data_root: std::env::var_os("PHOTO_DATA_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.into()),
        ..Default::default()
    };
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("参数 {:?} 缺少值", flag))?;
        match flag.to_str() {
            Some("--data-root") => options.data_root = value.into(),
            Some("--region") => {
                options.region = value.into_string().map_err(|_| "地区必须为 UTF-8")?
            }
            Some("--compare-region") => {
                options.compare = Some(value.into_string().map_err(|_| "地区必须为 UTF-8")?)
            }
            Some("--replay") => options.replay = Some(value.into()),
            _ => return Err(format!("未知参数 {:?}", flag)),
        }
    }
    for region in std::iter::once(options.region.as_str()).chain(options.compare.as_deref()) {
        if !region.is_empty() && !photo_recognize::CHINA_PROVINCES.contains(&region) {
            return Err(format!("未知识别地区：{region}"));
        }
    }
    if options.replay.is_some() && (!options.region.is_empty() || options.compare.is_some()) {
        return Err("Replay 不加载地区策略，不能与 region/compare-region 混用".into());
    }
    Ok(options)
}
fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn signature(path: &Path) -> Result<Value, EvaluationError> {
    let path = path.canonicalize()?;
    let mut file = std::fs::File::open(&path)?;
    let before = file.metadata()?;
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    let after = file.metadata()?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(EvaluationError::Invalid(format!(
            "签名期间文件发生变化：{}",
            path.display()
        )));
    }
    Ok(json!({"path":path,"bytes":after.len(),"sha256":hex_bytes(&digest.finalize())}))
}
fn captures(manifest: &EvaluationManifest, base: &Path) -> Result<Vec<Capture>, EvaluationError> {
    let mut seen = std::collections::HashSet::new();
    manifest
        .samples
        .iter()
        .map(|sample| {
            let path = Path::new(&sample.path);
            let path = if path.is_absolute() {
                path.into()
            } else {
                base.join(path)
            };
            let path: PathBuf = path;
            let path = path.canonicalize()?;
            if !seen.insert(path.clone()) {
                return Err(EvaluationError::Invalid(format!(
                    "样本 {} 重复引用同一图片",
                    sample.id
                )));
            }
            let metadata = std::fs::metadata(&path)?;
            if !metadata.is_file() || metadata.len() == 0 {
                return Err(EvaluationError::Invalid(format!(
                    "样本 {} 图片为空或不是文件",
                    sample.id
                )));
            }
            let format = ImageFormat::from_extension(
                path.extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default(),
            )
            .filter(|f| !f.is_other())
            .ok_or_else(|| {
                EvaluationError::Invalid(format!("样本 {} 不是支持的照片格式", sample.id))
            })?;
            Ok(Capture {
                base_name: path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into(),
                source_files: vec![SourceFile {
                    path,
                    format,
                    file_size: Some(metadata.len()),
                }],
                primary_index: 0,
            })
        })
        .collect()
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Replay {
    schema_version: u32,
    provenance: String,
    results: Vec<ReplayRow>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplayRow {
    id: String,
    elapsed_ms: f64,
    recognition: Option<Recognition>,
    error: Option<String>,
}
fn replay_run(manifest: &EvaluationManifest, path: &Path) -> Result<Value, EvaluationError> {
    let replay: Replay = serde_json::from_slice(&std::fs::read(path)?)?;
    if replay.schema_version != 1 || replay.provenance.trim().is_empty() {
        return Err(EvaluationError::Invalid(
            "Replay 必须有 schemaVersion=1 与 provenance".into(),
        ));
    }
    let mut map = HashMap::new();
    for row in replay.results {
        if row.recognition.is_some() == row.error.is_some()
            || map.insert(row.id.clone(), row).is_some()
        {
            return Err(EvaluationError::Invalid(
                "Replay id 重复或 recognition/error 必须恰有一个".into(),
            ));
        }
    }
    if map.len() != manifest.samples.len() {
        return Err(EvaluationError::Invalid("Replay 样本数与清单不一致".into()));
    }
    let rows: Vec<_> = manifest
        .samples
        .iter()
        .map(|sample| {
            let row = map
                .remove(&sample.id)
                .ok_or_else(|| EvaluationError::Invalid(format!("Replay 缺少 {}", sample.id)))?;
            evaluate_result(
                sample,
                match row.recognition {
                    Some(rec) => Ok(rec),
                    None => Err(row.error.unwrap()),
                },
                row.elapsed_ms,
            )
        })
        .collect::<Result<_, _>>()?;
    Ok(run_json(
        "Replay",
        "",
        false,
        false,
        false,
        None,
        None,
        0.,
        rows,
        Some(replay.provenance),
    ))
}
#[allow(clippy::too_many_arguments)]
fn run_json(
    mode: &str,
    region: &str,
    active: bool,
    bird_detector_active: bool,
    bird_classifier_active: bool,
    backend: Option<String>,
    version: Option<String>,
    init_ms: f64,
    rows: Vec<EvaluationRow>,
    provenance: Option<String>,
) -> Value {
    let summaries = summarize(&rows);
    let failed: Vec<_> = rows
        .iter()
        .filter(|r| {
            r.error.is_some()
                || r.score.complete_top1 == Some(false)
                || r.score.false_positive == Some(true)
                || r.score.matched_boxes < r.score.annotated_boxes
        })
        .map(|r| r.id.clone())
        .collect();
    json!({"mode":mode,"requestedRegion":region,"regionFilterActive":active,"birdDetectorActive":bird_detector_active,"birdClassifierActive":bird_classifier_active,"inferenceBackend":backend,"assetVersion":version,"initializationMs":init_ms,"replayProvenance":provenance,"summaries":summaries,"failedSampleIds":failed,"rows":rows})
}
fn infer_run(
    manifest: &EvaluationManifest,
    captures: &[Capture],
    root: &Path,
    region: &str,
) -> Result<Value, EvaluationError> {
    let started = Instant::now();
    let mut recognizer = Recognizer::with_region(
        &root.join("models"),
        &root.join("data/bird_catalog.db"),
        region,
    )
    .map_err(|e| EvaluationError::Invalid(format!("识别器初始化失败：{e}")))?;
    let initialization = started.elapsed().as_secs_f64() * 1000.;
    let backend = recognizer.backend().to_string();
    let version = recognizer.asset_version();
    let active = recognizer.region_filter_active();
    let bird_active = recognizer.bird_detector_active();
    let bird_cls_active = recognizer.bird_classifier_active();
    let mut rows = Vec::new();
    for (sample, capture) in manifest.samples.iter().zip(captures) {
        let started = Instant::now();
        let result = recognizer
            .recognize(capture, None, None)
            .map_err(|e| e.to_string());
        rows.push(evaluate_result(
            sample,
            result,
            started.elapsed().as_secs_f64() * 1000.,
        )?);
        eprintln!(
            "评测 {}/{}：{}",
            rows.len(),
            manifest.samples.len(),
            sample.id
        );
    }
    // 此识别器在返回后析构，第二地区顺序装配，不同时驻留两份模型。
    Ok(run_json(
        "ModelInference",
        region,
        active,
        bird_active,
        bird_cls_active,
        Some(backend),
        version,
        initialization,
        rows,
        None,
    ))
}
fn compare(base: &Value, other: &Value) -> Value {
    let mut corrected = Vec::new();
    let mut regressed = Vec::new();
    let mut changes = Vec::new();
    let mut error_excluded = Vec::new();
    let mut object_changes = Vec::new();
    let mut reduced_fp = Vec::new();
    let mut increased_fp = Vec::new();
    for (a, b) in base["rows"]
        .as_array()
        .unwrap()
        .iter()
        .zip(other["rows"].as_array().unwrap())
    {
        if !a["error"].is_null() || !b["error"].is_null() {
            error_excluded.push(a["id"].clone());
            continue; // 系统错误不能归因于地区过滤改善/退步。
        }
        if a["score"]["top1MatchedObjects"] != b["score"]["top1MatchedObjects"] {
            object_changes.push(json!({"id":a["id"],"baseMatched":a["score"]["top1MatchedObjects"],"comparisonMatched":b["score"]["top1MatchedObjects"],"expected":a["score"]["expectedObjects"]}));
        }
        if a["score"]["falsePositive"] == true && b["score"]["falsePositive"] == false {
            reduced_fp.push(a["id"].clone());
        }
        if a["score"]["falsePositive"] == false && b["score"]["falsePositive"] == true {
            increased_fp.push(a["id"].clone());
        }
        if a["score"]["completeTop1"] == false && b["score"]["completeTop1"] == true {
            corrected.push(a["id"].clone());
        }
        if a["score"]["completeTop1"] == true && b["score"]["completeTop1"] == false {
            regressed.push(a["id"].clone());
        }
        if a["recognition"]["taxon"] != b["recognition"]["taxon"] {
            changes.push(json!({"id":a["id"],"baseTaxon":a["recognition"]["taxon"],"comparisonTaxon":b["recognition"]["taxon"]}));
        }
    }
    json!({"correctedSampleIds":corrected,"regressedSampleIds":regressed,"changedPrimaryTaxa":changes,"objectMatchChanges":object_changes,"systemErrorExcludedIds":error_excluded,"reducedFalsePositiveIds":reduced_fp,"increasedFalsePositiveIds":increased_fp})
}
fn write_report(path: &Path, report: &Value) -> Result<(), EvaluationError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = std::io::BufWriter::new(staging.as_file_mut());
        serde_json::to_writer_pretty(&mut writer, report)?;
        writer.flush()?;
    }
    staging.as_file().sync_all()?;
    staging
        .persist_noclobber(path)
        .map_err(|e| EvaluationError::Io(e.error))?;
    Ok(())
}
fn execute(options: Options) -> Result<bool, EvaluationError> {
    if std::fs::symlink_metadata(&options.output).is_ok() {
        return Err(EvaluationError::Invalid(
            "报告路径已存在，不覆盖旧报告".into(),
        ));
    }
    let manifest_path = options.manifest.canonicalize()?;
    let bytes = std::fs::read(&manifest_path)?;
    let manifest: EvaluationManifest = serde_json::from_slice(&bytes)?;
    manifest.validate()?;
    let captures = captures(&manifest, manifest_path.parent().unwrap())?;
    let mut input_signatures = Vec::new();
    let mut duplicate_hashes = BTreeMap::<String, Vec<String>>::new();
    for (sample, capture) in manifest.samples.iter().zip(&captures) {
        let mut sig = signature(&capture.source_files[0].path)?;
        duplicate_hashes
            .entry(sig["sha256"].as_str().unwrap().into())
            .or_default()
            .push(sample.id.clone());
        sig["id"] = json!(sample.id);
        input_signatures.push(sig);
    }
    let assets = if options.replay.is_none() {
        let mut list = [
            "models/org_det.onnx",
            "models/bioclip2_model_int8.onnx",
            "data/bird_catalog.db",
            "data/taxon/txt_emb_bioclip-2.npy",
            "data/taxon/txt_emb_bioclip-2.json",
            "data/taxon/zh_names.json",
            "data/taxon/VERSION",
        ]
        .into_iter()
        .map(|path| signature(&options.data_root.join(path)))
        .collect::<Result<Vec<_>, _>>()?;
        for optional_rel in [
            "models/bird_det.onnx",
            "models/birdtrace.onnx",
            "data/taxon/birdtrace_map.json",
        ] {
            let opt_path = options.data_root.join(optional_rel);
            if opt_path.is_file() {
                list.push(signature(&opt_path)?);
            }
        }
        list
    } else {
        Vec::new()
    };
    let mut runs = Vec::new();
    if let Some(path) = &options.replay {
        runs.push(replay_run(&manifest, path)?);
    } else {
        runs.push(infer_run(
            &manifest,
            &captures,
            &options.data_root,
            &options.region,
        )?);
        if let Some(region) = &options.compare {
            runs.push(infer_run(&manifest, &captures, &options.data_root, region)?);
        }
    }
    let comparison = (runs.len() == 2).then(|| compare(&runs[0], &runs[1]));
    let errors = runs.iter().any(|r| {
        r["summaries"]["__all__"]["systemErrors"]
            .as_u64()
            .unwrap_or(0)
            > 0
    });
    let duplicate_ids: Vec<_> = duplicate_hashes
        .into_values()
        .filter(|ids| ids.len() > 1)
        .collect();
    let replay_signature = options.replay.as_ref().map(|p| signature(p)).transpose()?;
    let optional_regions = options.data_root.join("data/taxon/bird_regions.json");
    let region_signature = if options.replay.is_none() && optional_regions.is_file() {
        Some(signature(&optional_regions)?)
    } else {
        None
    };
    let report = json!({"schemaVersion":1,"manifestSha256":hex_bytes(&Sha256::digest(&bytes)),"manifest":manifest,"inputSignatures":input_signatures,"duplicateInputHashIds":duplicate_ids,"assetSignatures":assets,"regionDataSignature":region_signature,"replaySignature":replay_signature,"runs":runs,"regionComparison":comparison,
        "notes":["SyntheticTest 与 Replay 仅验证工具链，不代表真实照片准确率", "相似度不是正确概率，不设置硬拒识阈值", "Top5 = Top1 + 原排名前四个备选，未映射列仍占排名", "分类按主体一对一匹配真值；科信息缺失不猜测", "框指标按管线输出框匹配，含整图回退，不能当原始检测器检出率", "没有样本的指标输出 null；系统错误不算 negative 正确拒绝", "P50/P95为单张整管线墙钟时间，初始化单列；两地区顺序运行可能受缓存影响", "报告包含本地路径与标注来源，分享前审阅隐私；评测期间保持输入与资产不变"]});
    write_report(&options.output, &report)?;
    println!("报告：{}", options.output.display());
    for run in report["runs"].as_array().unwrap() {
        println!(
            "{} {}",
            run["mode"],
            serde_json::to_string(&run["summaries"]["__all__"])?
        );
    }
    Ok(!errors)
}
fn main() {
    let options = match options() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("参数错误：{e}
用法：recognition_eval <清单.json> <报告.json> [--data-root ROOT] [--region 省] [--compare-region 省] [--replay 预测.json]");
            std::process::exit(2)
        }
    };
    match execute(options) {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("评测失败：{e}");
            std::process::exit(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (tempfile::TempDir, Options) {
        let dir = tempfile::tempdir().unwrap();
        image::RgbImage::new(32, 24)
            .save(dir.path().join("image.jpg"))
            .unwrap();
        let manifest = json!({"schemaVersion":1,"name":"synthetic negative fixture","kind":"SyntheticTest","samples":[{"id":"negative-1","path":"image.jpg","group":"negative","annotationSource":"generated empty RGB image, no organism by construction","license":"generated test fixture","negative":true,"expected":[]}]});
        let recognition = json!({"status":"Unrecognized","taxon":null,"classIndex":null,"confidence":null,"bbox":null,"candidates":[],"failureStage":"None","recognizedAt":"fixture","subjects":[]});
        let replay = json!({"schemaVersion":1,"provenance":"synthetic replay fixture, NOT model inference","results":[{"id":"negative-1","elapsedMs":3.5,"recognition":recognition,"error":null}]});
        std::fs::write(
            dir.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("replay.json"),
            serde_json::to_vec(&replay).unwrap(),
        )
        .unwrap();
        let options = Options {
            manifest: dir.path().join("manifest.json"),
            output: dir.path().join("report.json"),
            data_root: dir.path().join("missing-assets"),
            replay: Some(dir.path().join("replay.json")),
            ..Default::default()
        };
        (dir, options)
    }
    #[test]
    fn test_replay_report_is_explicit_and_never_writes_picture_database() {
        let (dir, options) = setup();
        let before = std::fs::read(dir.path().join("image.jpg")).unwrap();
        assert!(execute(options).unwrap());
        let report: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("report.json")).unwrap())
                .unwrap();
        assert_eq!(report["runs"][0]["mode"], "Replay");
        assert_eq!(report["manifest"]["kind"], "SyntheticTest");
        assert_eq!(
            report["runs"][0]["summaries"]["__all__"]["negativeFalsePositiveRate"],
            0.0
        );
        assert!(!dir.path().join(".pt").exists());
        assert!(!dir.path().join("missing-assets").exists());
        assert_eq!(std::fs::read(dir.path().join("image.jpg")).unwrap(), before);
        assert_eq!(
            report["inputSignatures"][0]["sha256"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
    }
    #[test]
    fn test_existing_report_is_never_overwritten() {
        let (dir, options) = setup();
        std::fs::write(&options.output, b"old-report").unwrap();
        assert!(execute(options).is_err());
        assert_eq!(
            std::fs::read(dir.path().join("report.json")).unwrap(),
            b"old-report"
        );
    }
    #[test]
    fn test_replay_missing_or_duplicate_rows_fail_without_report() {
        let (dir, options) = setup();
        std::fs::write(
            options.replay.as_ref().unwrap(),
            br#"{"schemaVersion":1,"provenance":"fixture","results":[]}"#,
        )
        .unwrap();
        assert!(execute(options).is_err());
        assert!(!dir.path().join("report.json").exists());
    }
    #[test]
    fn test_missing_assets_are_honest_and_no_report_claims_model_success() {
        let (dir, mut options) = setup();
        options.replay = None;
        assert!(execute(options).is_err());
        assert!(!dir.path().join("report.json").exists());
    }
    #[test]
    fn test_atomic_report_refuses_conflict_and_leaves_no_staging() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        std::fs::write(&path, b"existing").unwrap();
        assert!(write_report(&path, &json!({"new":true})).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn test_region_comparison_excludes_system_errors_and_reports_partial_object_changes() {
        let base = json!({"rows":[{"id":"bad","error":"decode","score":{"completeTop1":false}},{"id":"multi","error":null,"score":{"completeTop1":false,"top1MatchedObjects":1,"expectedObjects":3}}]});
        let other = json!({"rows":[{"id":"bad","error":null,"score":{"completeTop1":true}},{"id":"multi","error":null,"score":{"completeTop1":false,"top1MatchedObjects":2,"expectedObjects":3}}]});
        let result = compare(&base, &other);
        assert_eq!(result["correctedSampleIds"], json!([]));
        assert_eq!(result["systemErrorExcludedIds"], json!(["bad"]));
        assert_eq!(result["objectMatchChanges"][0]["id"], "multi");
    }
}
