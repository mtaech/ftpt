#!/usr/bin/env python3
"""评测工具链冒烟：独立临时素材、模拟计分与可选真实模型负例，不把模拟标签当准确率。"""
import argparse
import hashlib
import json
import subprocess
import tempfile
from pathlib import Path
from PIL import Image


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--data-root", type=Path)
    parser.add_argument("--model", action="store_true")
    parser.add_argument("--compare-region", default="浙江省")
    args = parser.parse_args()
    root = Path(tempfile.mkdtemp(prefix="pt-evaluation-smoke-"))
    paths = []
    for seed in range(2):
        path = root / f"texture-{seed}.jpg"
        image = Image.new("RGB", (160, 120))
        image.putdata([((x * 17 + seed * 61) % 256, (y * 19 + seed * 71) % 256, (x ^ y ^ (seed * 97)) % 256) for y in range(120) for x in range(160)])
        image.save(path)
        paths.append(path)
    before = {p.name: digest(p) for p in paths}
    manifest = {"schemaVersion": 1, "name": "procedural non-biological pipeline smoke", "kind": "SyntheticTest", "samples": [
        {"id": f"texture-{i}", "path": p.name, "group": "synthetic-negative", "annotationSource": "procedurally generated texture; no organism by construction, NOT a photographic accuracy set", "license": "generated test fixture", "negative": True, "expected": []} for i, p in enumerate(paths)]}
    manifest_path = root / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False), encoding="utf-8")
    empty_rec = {"status": "Unrecognized", "taxon": None, "classIndex": None, "confidence": None, "bbox": None, "candidates": [], "failureStage": "None", "recognizedAt": "synthetic-replay", "subjects": []}
    replay = {"schemaVersion": 1, "provenance": "synthetic expected rejection fixture; replay is NOT model inference", "results": [
        {"id": f"texture-{i}", "elapsedMs": 1.0 + i, "recognition": empty_rec, "error": None} for i in range(2)]}
    replay_path = root / "replay.json"
    replay_path.write_text(json.dumps(replay), encoding="utf-8")
    binary = str(args.binary.resolve())
    replay_output = root / "replay-report.json"
    command = [binary, str(manifest_path), str(replay_output), "--replay", str(replay_path)]
    subprocess.run(command, check=True)
    report = json.loads(replay_output.read_text(encoding="utf-8"))
    assert report["runs"][0]["mode"] == "Replay"
    assert report["manifest"]["kind"] == "SyntheticTest"
    assert report["runs"][0]["summaries"]["__all__"]["top1ObjectRecall"] is None
    assert report["runs"][0]["summaries"]["__all__"]["negativeFalsePositiveRate"] == 0.0
    saved = replay_output.read_bytes()
    assert subprocess.run(command, capture_output=True).returncode != 0
    assert replay_output.read_bytes() == saved, "已有报告被覆盖"
    # 错误样本仍写报告，但退出非零；不能把系统错误算作正确拒绝。
    replay["results"][0]["recognition"] = None
    replay["results"][0]["error"] = "synthetic decode failure"
    replay_path.write_text(json.dumps(replay), encoding="utf-8")
    error_output = root / "error-report.json"
    error_command = [binary, str(manifest_path), str(error_output), "--replay", str(replay_path)]
    assert subprocess.run(error_command).returncode == 1
    error_report = json.loads(error_output.read_text(encoding="utf-8"))
    assert error_report["runs"][0]["summaries"]["__all__"]["systemErrors"] == 1
    assert error_report["runs"][0]["summaries"]["__all__"]["evaluatedNegatives"] == 1
    # 管线把解码失败封在 Ok(Recognition{failureStage:Assets}) 里，回放同样的原生结构。
    replay["results"][0]["recognition"] = dict(empty_rec, status="NeedsReview", failureStage="Assets")
    replay["results"][0]["error"] = None
    replay_path.write_text(json.dumps(replay), encoding="utf-8")
    embedded_output = root / "embedded-assets-report.json"
    embedded_command = [binary, str(manifest_path), str(embedded_output), "--replay", str(replay_path)]
    assert subprocess.run(embedded_command).returncode == 1, "Assets 阶段必须按系统故障非零退出"
    embedded = json.loads(embedded_output.read_text(encoding="utf-8"))
    embedded_all = embedded["runs"][0]["summaries"]["__all__"]
    assert embedded_all["systemErrors"] == 1
    assert embedded_all["evaluatedNegatives"] == 1, "另一张仍然可评"
    assert embedded_all["negativeFalsePositiveRate"] == 0.0
    assert embedded["runs"][0]["rows"][0]["error"], "必须保留系统故障说明"
    if args.model:
        if not args.data_root:
            parser.error("--model 需要 --data-root")
        output = root / "model-report.json"
        subprocess.run([binary, str(manifest_path), str(output), "--data-root", str(args.data_root.resolve()), "--compare-region", args.compare_region], check=True)
        real = json.loads(output.read_text(encoding="utf-8"))
        assert len(real["runs"]) == 2
        assert all(r["mode"] == "ModelInference" and r["summaries"]["__all__"]["systemErrors"] == 0 for r in real["runs"])
        assert len(real["assetSignatures"]) >= 7
        assert real["runs"][0]["summaries"]["__all__"]["top1ObjectRecall"] is None
        # 地区资产缺失时 BioCLIP 会静默回退全国；必须证明过滤真的按地区启用，否则不许宣称对照通过。
        assert real["regionDataSignature"], "缺少 bird_regions.json，地区过滤不可能生效"
        assert real["runs"][0]["requestedRegion"] == "" and real["runs"][0]["regionFilterActive"] is False
        assert real["runs"][1]["requestedRegion"] == args.compare_region and real["runs"][1]["regionFilterActive"] is True
        # 真实解码失败：非空 .jpg 但内容不是图片，管线返回 Ok(NeedsReview(Assets))。
        broken = root / "broken.jpg"
        broken.write_bytes(b"this is not a jpeg payload" * 64)
        broken_manifest = {"schemaVersion": 1, "name": "real decode failure smoke", "kind": "SyntheticTest", "samples": [
            {"id": "broken", "path": "broken.jpg", "group": "synthetic-negative", "annotationSource": "deliberately corrupt non-empty file", "license": "generated test fixture", "negative": True, "expected": []},
            dict(manifest["samples"][0])]}
        broken_manifest_path = root / "broken-manifest.json"
        broken_manifest_path.write_text(json.dumps(broken_manifest, ensure_ascii=False), encoding="utf-8")
        broken_output = root / "broken-report.json"
        assert subprocess.run([binary, str(broken_manifest_path), str(broken_output), "--data-root", str(args.data_root.resolve())]).returncode == 1, "真实解码失败必须非零退出"
        broken_report = json.loads(broken_output.read_text(encoding="utf-8"))
        broken_all = broken_report["runs"][0]["summaries"]["__all__"]
        assert broken_all["systemErrors"] == 1, broken_all
        assert broken_all["evaluatedNegatives"] == 1, "损坏图不能被算作正确拒识"
        broken_rows = {row["id"]: row for row in broken_report["runs"][0]["rows"]}
        assert broken_rows["broken"]["error"], "必须记录真实解码故障"
        assert broken_rows["broken"]["recognition"]["failureStage"] == "Assets"
        print(f"MODEL_PIPELINE_PASS: 真实模型 + {args.compare_region} 过滤已确认生效，真实解码失败按系统故障处理；负例纹理不代表真实照片准确率")
    assert not (root / ".pt").exists()
    assert all(digest(p) == before[p.name] for p in paths)
    print(f"EVALUATION_SMOKE_PASS: 图片未变、无 .pt 写入、报告模式明确、错误非零；产物保留在 {root}")


if __name__ == "__main__":
    main()
