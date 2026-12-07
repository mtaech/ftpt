//! 识别评测的清单、纯计分与汇总。模拟输出只验证计分，不等价于模型准确率。
use photo_domain::{BBox, Recognition, RecognitionFailureStage, TaxonMatch};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum EvaluationError {
    #[error("评测 IO 错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("评测 JSON 错误：{0}")]
    Json(#[from] serde_json::Error),
    #[error("评测清单无效：{0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DatasetKind {
    RealPhotographs,
    SyntheticTest,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpectedRank {
    Species,
    Genus,
    Family,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ExpectedTaxon {
    pub rank: ExpectedRank,
    /// 同一真值可接受的学名/同物异名，必须由标注者明确给出，计分不猜测同义词。
    pub latin_names: Vec<String>,
    #[serde(default)]
    pub bbox: Option<BBox>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EvaluationSample {
    pub id: String,
    pub path: String,
    pub group: String,
    pub annotation_source: String,
    pub license: String,
    pub negative: bool,
    pub expected: Vec<ExpectedTaxon>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EvaluationManifest {
    pub schema_version: u32,
    pub name: String,
    pub kind: DatasetKind,
    pub samples: Vec<EvaluationSample>,
}

impl EvaluationManifest {
    pub fn load(path: &Path) -> Result<Self, EvaluationError> {
        let manifest: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        manifest.validate()?;
        Ok(manifest)
    }
    pub fn validate(&self) -> Result<(), EvaluationError> {
        let invalid = |reason: String| EvaluationError::Invalid(reason);
        if self.schema_version != 1 || self.name.trim().is_empty() || self.samples.is_empty() {
            return Err(invalid(
                "需要 schemaVersion=1、非空 name 与非空 samples".into(),
            ));
        }
        let mut ids = HashSet::new();
        let mut paths = HashSet::new();
        for sample in &self.samples {
            if sample.id.trim().is_empty()
                || !ids.insert(sample.id.as_str())
                || sample.path.trim().is_empty()
                || !paths.insert(sample.path.as_str())
            {
                return Err(invalid(format!("样本 {}：id/path 为空或重复", sample.id)));
            }
            if sample.group.trim().is_empty()
                || sample.group.trim() == "__all__"
                || sample.annotation_source.trim().is_empty()
                || sample.license.trim().is_empty()
            {
                return Err(invalid(format!(
                    "样本 {}：需要 group、annotationSource、license",
                    sample.id
                )));
            }
            if sample.negative != sample.expected.is_empty() {
                return Err(invalid(format!(
                    "样本 {}：negative 必须无真值，非 negative 必须有真值",
                    sample.id
                )));
            }
            for expected in &sample.expected {
                let names: HashSet<_> =
                    expected.latin_names.iter().map(|s| normalized(s)).collect();
                if names.is_empty()
                    || names.contains("")
                    || names.len() != expected.latin_names.len()
                    || names.iter().any(|s| s == "todo" || s == "unknown")
                {
                    return Err(invalid(format!(
                        "样本 {}：真值学名为空、重复或占位符",
                        sample.id
                    )));
                }
                if expected.bbox.is_some_and(|bbox| !valid_bbox(bbox)) {
                    return Err(invalid(format!(
                        "样本 {}：真值框必须为有限、正面积的 0..1 坐标",
                        sample.id
                    )));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SampleScore {
    pub expected_objects: usize,
    pub top1_matched_objects: usize,
    pub top5_matched_objects: usize,
    pub complete_top1: Option<bool>,
    pub annotated_boxes: usize,
    pub matched_boxes: usize,
    pub invalid_prediction_boxes: usize,
    pub false_positive: Option<bool>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct EvaluationRow {
    pub id: String,
    pub group: String,
    pub negative: bool,
    pub elapsed_ms: f64,
    pub score: SampleScore,
    pub recognition: Option<Recognition>,
    pub error: Option<String>,
}

struct SubjectPrediction<'a> {
    bbox: Option<BBox>,
    top1: Option<&'a TaxonMatch>,
    alternatives: &'a [photo_domain::TaxonCandidate],
}
fn predictions(recognition: &Recognition) -> Vec<SubjectPrediction<'_>> {
    if recognition.subjects.is_empty() {
        if recognition.taxon.is_none()
            && recognition.candidates.is_empty()
            && recognition.bbox.is_none()
        {
            return Vec::new();
        }
        vec![SubjectPrediction {
            bbox: recognition.bbox,
            top1: recognition.taxon.as_ref(),
            alternatives: &recognition.candidates,
        }]
    } else {
        recognition
            .subjects
            .iter()
            .map(|s| SubjectPrediction {
                bbox: Some(s.bbox),
                top1: s.taxon.as_ref(),
                alternatives: &s.candidates,
            })
            .collect()
    }
}
fn normalized(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn matches_taxon(expected: &ExpectedTaxon, prediction: &TaxonMatch) -> bool {
    let name = match expected.rank {
        ExpectedRank::Species => prediction.latin_name.as_str(),
        ExpectedRank::Genus => prediction
            .ranks
            .get(5)
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or_else(|| {
                prediction
                    .latin_name
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
            }),
        ExpectedRank::Family => prediction.ranks.get(4).map(String::as_str).unwrap_or(""),
    };
    let name = normalized(name);
    !name.is_empty()
        && expected
            .latin_names
            .iter()
            .any(|expected| normalized(expected) == name)
}
fn valid_bbox(b: BBox) -> bool {
    [b.x1, b.y1, b.x2, b.y2]
        .into_iter()
        .all(|v| v.is_finite() && (0.0..=1.0).contains(&v))
        && b.x1 < b.x2
        && b.y1 < b.y2
}
pub fn bbox_iou(a: BBox, b: BBox) -> f32 {
    if !valid_bbox(a) || !valid_bbox(b) {
        return 0.;
    }
    let overlap =
        (a.x2.min(b.x2) - a.x1.max(b.x1)).max(0.) * (a.y2.min(b.y2) - a.y1.max(b.y1)).max(0.);
    let union = (a.x2 - a.x1) * (a.y2 - a.y1) + (b.x2 - b.x1) * (b.y2 - b.y1) - overlap;
    if union > 0. { overlap / union } else { 0. }
}

/// 最大基数二分匹配：一个主体/框最多匹配一个真值，不用贪心把一个主体算成多只。
fn match_count(edges: &[Vec<bool>], predictions: usize) -> usize {
    fn augment(
        gt: usize,
        edges: &[Vec<bool>],
        visited: &mut [bool],
        owner: &mut [Option<usize>],
    ) -> bool {
        for prediction in 0..owner.len() {
            if !edges[gt][prediction] || visited[prediction] {
                continue;
            }
            visited[prediction] = true;
            if owner[prediction].is_none()
                || augment(owner[prediction].unwrap(), edges, visited, owner)
            {
                owner[prediction] = Some(gt);
                return true;
            }
        }
        false
    }
    let mut owner = vec![None; predictions];
    (0..edges.len())
        .filter(|&gt| augment(gt, edges, &mut vec![false; predictions], &mut owner))
        .count()
}

/// 管线把系统故障封在 Ok(Recognition) 内：Assets = 解码/资源失败；
/// Classification = 检测推理失败或分类器返回 Err（业务上的「映射不上」是 Mapping，
/// 检测无框是 Detection，二者都不是系统故障）。多主体时顶层可能是 None，
/// 因此还要逐个主体看 failure。
fn embedded_system_failure(recognition: &Recognition) -> Option<String> {
    let is_system = |stage: RecognitionFailureStage| {
        matches!(
            stage,
            RecognitionFailureStage::Assets | RecognitionFailureStage::Classification
        )
    };
    if is_system(recognition.failure_stage) {
        return Some(format!(
            "识别管线系统故障（{}）",
            recognition.failure_stage.as_str()
        ));
    }
    if let Some(subject) = recognition.subjects.iter().find(|s| is_system(s.failure)) {
        return Some(format!(
            "主体 {} 识别系统故障（{}）",
            subject.index,
            subject.failure.as_str()
        ));
    }
    None
}

pub fn evaluate_result(
    sample: &EvaluationSample,
    result: Result<Recognition, String>,
    elapsed_ms: f64,
) -> Result<EvaluationRow, EvaluationError> {
    if !elapsed_ms.is_finite() || elapsed_ms < 0. {
        return Err(EvaluationError::Invalid("elapsedMs 必须有限且非负".into()));
    }
    let (recognition, mut error) = match result {
        Ok(r) => (Some(r), None),
        Err(e) => (None, Some(e)),
    };
    if let Some(recognition) = &recognition {
        // 管线把解码/推理故障包在 Ok 里（Assets / Classification）；只看外层 Err 会把
        // 系统故障误当成「模型没识别出来」，让负例伪装成正确拒识。
        if let Some(reason) = embedded_system_failure(recognition) {
            error = Some(reason);
        }
    }
    let system_error = error.is_some();
    let mut score = SampleScore {
        expected_objects: sample.expected.len(),
        annotated_boxes: sample.expected.iter().filter(|e| e.bbox.is_some()).count(),
        ..Default::default()
    };
    if let Some(recognition) = &recognition {
        let subjects = predictions(recognition);
        if sample.negative {
            if !system_error {
                score.false_positive = Some(subjects.iter().any(|s| s.top1.is_some()));
            }
        } else {
            let top1: Vec<Vec<bool>> = sample
                .expected
                .iter()
                .map(|e| {
                    subjects
                        .iter()
                        .map(|s| s.top1.is_some_and(|p| matches_taxon(e, p)))
                        .collect()
                })
                .collect();
            let top5: Vec<Vec<bool>> = sample
                .expected
                .iter()
                .map(|e| {
                    subjects
                        .iter()
                        .map(|s| {
                            s.top1.is_some_and(|p| matches_taxon(e, p))
                                || s.alternatives
                                    .iter()
                                    .take(4)
                                    .any(|c| c.taxon.as_ref().is_some_and(|p| matches_taxon(e, p)))
                        })
                        .collect()
                })
                .collect();
            score.top1_matched_objects = match_count(&top1, subjects.len());
            score.top5_matched_objects = match_count(&top5, subjects.len());
            let boxes: Vec<Vec<bool>> = sample
                .expected
                .iter()
                .filter_map(|e| e.bbox)
                .map(|gt| {
                    subjects
                        .iter()
                        .map(|s| s.bbox.is_some_and(|p| bbox_iou(gt, p) >= 0.5))
                        .collect()
                })
                .collect();
            score.matched_boxes = match_count(&boxes, subjects.len());
        }
        score.invalid_prediction_boxes = subjects
            .iter()
            .filter(|s| s.bbox.is_some_and(|b| !valid_bbox(b)))
            .count();
    }
    if !sample.negative {
        // 系统故障不算「模型判错」也不算「完整成功」：保留命中分母，但不给完整通关。
        score.complete_top1 = Some(!system_error && score.top1_matched_objects == score.expected_objects);
    }
    Ok(EvaluationRow {
        id: sample.id.clone(),
        group: sample.group.clone(),
        negative: sample.negative,
        elapsed_ms,
        score,
        recognition,
        error,
    })
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct GroupSummary {
    pub samples: usize,
    pub positive_samples: usize,
    pub negative_samples: usize,
    pub system_errors: usize,
    pub expected_objects: usize,
    pub top1_matched_objects: usize,
    pub top5_matched_objects: usize,
    pub complete_top1_photos: usize,
    pub annotated_boxes: usize,
    pub matched_boxes: usize,
    pub evaluated_negatives: usize,
    pub false_positives: usize,
    pub top1_object_recall: Option<f64>,
    pub top5_object_recall: Option<f64>,
    pub complete_top1_photo_rate: Option<f64>,
    pub output_box_recall_iou_05: Option<f64>,
    pub negative_false_positive_rate: Option<f64>,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
}
fn ratio(value: usize, total: usize) -> Option<f64> {
    (total > 0).then(|| value as f64 / total as f64)
}
pub fn percentile(values: &[f64], fraction: f64) -> Option<f64> {
    if values.is_empty() || !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
        return None;
    }
    let mut values = values.to_vec();
    values.sort_by(f64::total_cmp);
    values
        .get(
            ((values.len() as f64 * fraction).ceil() as usize)
                .saturating_sub(1)
                .min(values.len() - 1),
        )
        .copied()
}
pub fn summarize(rows: &[EvaluationRow]) -> BTreeMap<String, GroupSummary> {
    let mut groups = BTreeMap::<String, (GroupSummary, Vec<f64>)>::new();
    for row in rows {
        for group in ["__all__", row.group.as_str()] {
            let (summary, times) = groups.entry(group.into()).or_default();
            summary.samples += 1;
            summary.positive_samples += usize::from(!row.negative);
            summary.negative_samples += usize::from(row.negative);
            summary.system_errors += usize::from(row.error.is_some());
            summary.expected_objects += row.score.expected_objects;
            summary.top1_matched_objects += row.score.top1_matched_objects;
            summary.top5_matched_objects += row.score.top5_matched_objects;
            summary.complete_top1_photos += usize::from(row.score.complete_top1 == Some(true));
            summary.annotated_boxes += row.score.annotated_boxes;
            summary.matched_boxes += row.score.matched_boxes;
            if let Some(fp) = row.score.false_positive {
                summary.evaluated_negatives += 1;
                summary.false_positives += usize::from(fp);
            }
            times.push(row.elapsed_ms);
        }
    }
    groups
        .into_iter()
        .map(|(name, (mut summary, times))| {
            summary.top1_object_recall =
                ratio(summary.top1_matched_objects, summary.expected_objects);
            summary.top5_object_recall =
                ratio(summary.top5_matched_objects, summary.expected_objects);
            summary.complete_top1_photo_rate =
                ratio(summary.complete_top1_photos, summary.positive_samples);
            summary.output_box_recall_iou_05 =
                ratio(summary.matched_boxes, summary.annotated_boxes);
            summary.negative_false_positive_rate =
                ratio(summary.false_positives, summary.evaluated_negatives);
            summary.latency_p50_ms = percentile(&times, 0.5);
            summary.latency_p95_ms = percentile(&times, 0.95);
            (name, summary)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{
        CnLevel, RecognitionFailureStage, RecognitionStatus, SubjectRecognition, TaxonCandidate,
    };
    fn taxon(name: &str) -> TaxonMatch {
        TaxonMatch {
            taxon_id: None,
            cn_name: String::new(),
            latin_name: name.into(),
            cn_level: CnLevel::Missing,
            ranks: vec![],
        }
    }
    fn sample(names: &[&str]) -> EvaluationSample {
        EvaluationSample {
            id: "fixture".into(),
            path: "fixture.jpg".into(),
            group: "birds".into(),
            annotation_source: "synthetic unit fixture".into(),
            license: "test fixture".into(),
            negative: names.is_empty(),
            expected: names
                .iter()
                .map(|n| ExpectedTaxon {
                    rank: ExpectedRank::Species,
                    latin_names: vec![(*n).into()],
                    bbox: None,
                })
                .collect(),
        }
    }
    fn rec(name: Option<&str>, alternatives: &[Option<&str>]) -> Recognition {
        Recognition {
            status: if name.is_some() {
                RecognitionStatus::Confirmed
            } else {
                RecognitionStatus::Unrecognized
            },
            taxon: name.map(taxon),
            class_index: name.map(|_| 0),
            confidence: name.map(|_| 75.),
            bbox: None,
            candidates: alternatives
                .iter()
                .enumerate()
                .map(|(i, n)| TaxonCandidate {
                    class_index: i as u32 + 1,
                    confidence: 70. - i as f32,
                    taxon: n.map(taxon),
                })
                .collect(),
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "fixture".into(),
            subjects: vec![],
        }
    }
    #[test]
    fn test_top5_counts_top1_plus_only_four_original_ranked_alternatives() {
        let truth = sample(&["Correct bird"]);
        assert_eq!(
            evaluate_result(
                &truth,
                Ok(rec(Some("Wrong bird"), &[Some("Correct bird")])),
                1.
            )
            .unwrap()
            .score
            .top5_matched_objects,
            1
        );
        let result = evaluate_result(
            &truth,
            Ok(rec(
                Some("Wrong bird"),
                &[None, None, None, None, Some("Correct bird")],
            )),
            1.,
        )
        .unwrap();
        assert_eq!(
            result.score.top5_matched_objects, 0,
            "不能跳过未映射列把第六名算进Top5"
        );
    }
    #[test]
    fn test_one_subject_cannot_satisfy_two_ground_truth_objects() {
        let result = evaluate_result(
            &sample(&["Correct bird", "Correct bird"]),
            Ok(rec(Some("Correct bird"), &[])),
            1.,
        )
        .unwrap();
        assert_eq!(
            (
                result.score.top1_matched_objects,
                result.score.top5_matched_objects
            ),
            (1, 1)
        );
        assert_eq!(result.score.complete_top1, Some(false));
    }
    #[test]
    fn test_bipartite_matching_is_not_greedy() {
        assert_eq!(match_count(&[vec![true, true], vec![true, false]], 2), 2);
    }
    #[test]
    fn test_multisubject_uses_all_subjects_without_double_counting_primary() {
        let mut recognition = rec(Some("Bird alpha"), &[]);
        recognition.subjects = ["Bird alpha", "Bird beta"]
            .iter()
            .enumerate()
            .map(|(i, n)| SubjectRecognition {
                index: i as u32,
                bbox: BBox::new(0., 0., 1., 1.),
                taxon: Some(taxon(n)),
                class_index: Some(i as u32),
                confidence: Some(75.),
                candidates: vec![],
                failure: RecognitionFailureStage::None,
                source: photo_domain::SubjectSource::Auto,
                verified: false,
            })
            .collect();
        let result =
            evaluate_result(&sample(&["Bird alpha", "Bird beta"]), Ok(recognition), 3.).unwrap();
        assert_eq!(result.score.top1_matched_objects, 2);
        assert_eq!(result.score.complete_top1, Some(true));
    }
    #[test]
    fn test_expected_rank_and_alias_are_explicit() {
        let mut expected = ExpectedTaxon {
            rank: ExpectedRank::Genus,
            latin_names: vec!["Corvus".into()],
            bbox: None,
        };
        assert!(matches_taxon(&expected, &taxon("Corvus corax")));
        expected.rank = ExpectedRank::Family;
        expected.latin_names = vec!["Corvidae".into()];
        assert!(
            !matches_taxon(&expected, &taxon("Corvus corax")),
            "没有科信息不猜测"
        );
        let mut predicted = taxon("Corvus corax");
        predicted.ranks = vec!["".into(); 7];
        predicted.ranks[4] = "Corvidae".into();
        assert!(matches_taxon(&expected, &predicted));
        expected.rank = ExpectedRank::Species;
        expected.latin_names = vec!["Corvus corax".into(), "Alias bird".into()];
        assert!(matches_taxon(&expected, &taxon("Alias bird")));
    }
    #[test]
    fn test_box_matching_uses_iou_and_unique_predictions() {
        let mut truth = sample(&["Bird alpha", "Bird alpha"]);
        for e in &mut truth.expected {
            e.bbox = Some(BBox::new(0., 0., 1., 1.));
        }
        let mut prediction = rec(Some("Bird alpha"), &[]);
        prediction.bbox = Some(BBox::new(0., 0., 1., 1.));
        let result = evaluate_result(&truth, Ok(prediction), 1.).unwrap();
        assert_eq!(
            (result.score.annotated_boxes, result.score.matched_boxes),
            (2, 1)
        );
        assert_eq!(
            bbox_iou(BBox::new(0., 0., 0.2, 0.2), BBox::new(0.8, 0.8, 1., 1.)),
            0.
        );
    }
    #[test]
    fn test_embedded_assets_failure_is_error_not_negative_rejection() {
        let mut prediction=rec(None,&[]);
        prediction.status=RecognitionStatus::NeedsReview;
        prediction.failure_stage=RecognitionFailureStage::Assets;
        let row=evaluate_result(&sample(&[]),Ok(prediction),1.).unwrap();
        assert!(row.error.is_some(), "管线 decode 返回 Ok 也必须辨识系统故障");
        assert!(row.recognition.is_some(), "保留原始诊断");
        assert_eq!(row.score.false_positive,None);
        let summaries=summarize(&[row]);assert_eq!(summaries["__all__"].system_errors,1);assert_eq!(summaries["__all__"].evaluated_negatives,0);
    }
    #[test]
    fn test_partial_subject_classification_failure_is_not_complete_success() {
        let mut prediction=rec(Some("Bird alpha"),&[]);
        prediction.subjects=vec![
            SubjectRecognition {index:0,bbox:BBox::new(0.,0.,1.,1.),taxon:Some(taxon("Bird alpha")),class_index:Some(0),confidence:Some(75.),candidates:vec![],failure:RecognitionFailureStage::None,source:photo_domain::SubjectSource::Auto,verified:false},
            SubjectRecognition {index:1,bbox:BBox::new(0.,0.,0.5,0.5),taxon:None,class_index:None,confidence:None,candidates:vec![],failure:RecognitionFailureStage::Classification,source:photo_domain::SubjectSource::Auto,verified:false},
        ];
        // 主体0成功时顶层 failure=None，不能只看顶层。
        let row=evaluate_result(&sample(&["Bird alpha"]),Ok(prediction),1.).unwrap();
        assert!(row.error.is_some());assert_eq!(row.score.complete_top1,Some(false));
    }
    #[test]
    fn test_detection_no_subject_and_mapping_are_business_outcomes_not_system_errors() {
        for stage in [RecognitionFailureStage::Detection,RecognitionFailureStage::Mapping] {
            let mut prediction=rec(None,&[]);prediction.failure_stage=stage;
            let row=evaluate_result(&sample(&[]),Ok(prediction),1.).unwrap();
            assert!(row.error.is_none());assert_eq!(row.score.false_positive,Some(false));
        }
    }
    #[test]
    fn test_negative_system_error_is_not_a_successful_rejection() {
        let row = evaluate_result(&sample(&[]), Err("decode error".into()), 1.).unwrap();
        let summary = summarize(&[row]);
        let overall = &summary["__all__"];
        assert_eq!(overall.system_errors, 1);
        assert_eq!(overall.evaluated_negatives, 0);
        assert_eq!(overall.negative_false_positive_rate, None);
    }
    #[test]
    fn test_negative_claim_is_false_positive_and_empty_claim_is_rejected() {
        let yes = evaluate_result(&sample(&[]), Ok(rec(Some("Bird alpha"), &[])), 1.).unwrap();
        let no = evaluate_result(&sample(&[]), Ok(rec(None, &[])), 2.).unwrap();
        assert_eq!(yes.score.false_positive, Some(true));
        assert_eq!(no.score.false_positive, Some(false));
        let summaries = summarize(&[yes, no]);
        assert_eq!(summaries["__all__"].negative_false_positive_rate, Some(0.5));
        assert_eq!(summaries["__all__"].top1_object_recall, None);
    }
    #[test]
    fn test_summary_errors_penalize_positive_recall_and_complete_photo_rate() {
        let yes = evaluate_result(
            &sample(&["Bird alpha"]),
            Ok(rec(Some("Bird alpha"), &[])),
            2.,
        )
        .unwrap();
        let mut other = sample(&["Bird alpha"]);
        other.group = "plants".into();
        let no = evaluate_result(&other, Err("system error".into()), 5.).unwrap();
        let summaries = summarize(&[yes, no]);
        assert_eq!(summaries["__all__"].top1_object_recall, Some(0.5));
        assert_eq!(summaries["__all__"].complete_top1_photo_rate, Some(0.5));
        assert_eq!(summaries["plants"].system_errors, 1);
    }
    #[test]
    fn test_manifest_rejects_unlabelled_positive_duplicate_ids_and_reserved_group() {
        let mut manifest = EvaluationManifest {
            schema_version: 1,
            name: "fixture".into(),
            kind: DatasetKind::SyntheticTest,
            samples: vec![sample(&["Bird alpha"])],
        };
        assert!(manifest.validate().is_ok());
        manifest.samples[0].negative = true;
        assert!(manifest.validate().is_err());
        manifest.samples[0].negative = false;
        manifest.samples.push(sample(&["Bird beta"]));
        assert!(manifest.validate().is_err());
        manifest.samples.truncate(1);
        manifest.samples[0].group = "__all__".into();
        assert!(manifest.validate().is_err());
    }
    #[test]
    fn test_invalid_bbox_and_latency_are_not_silently_accepted() {
        let invalid = BBox {
            x1: 0.8,
            y1: 0.8,
            x2: 0.2,
            y2: 0.2,
        };
        assert_eq!(bbox_iou(invalid, BBox::new(0., 0., 1., 1.)), 0.);
        assert!(evaluate_result(&sample(&[]), Ok(rec(None, &[])), f64::NAN).is_err());
        assert_eq!(percentile(&[], 0.95), None);
        assert_eq!(percentile(&[4., 1., 3., 2.], 0.5), Some(2.));
    }
}
