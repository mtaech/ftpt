#!/usr/bin/env python3
"""按照片级许可抓取识别评测 bootstrap 素材（iNaturalist 第一方 API）。

只下载「观测为 Research Grade、分类等级为 species、非圈养、且照片本身许可为
CC0/CC BY/CC BY-SA」的图片；逐张记录观测 ID、照片 ID、作者、许可、鉴定数与一致数。
标签是平台社区共识，不是本项目专家复核，报告与清单都按这个口径写。

图片写入 --out（默认 data/evaluation/bootstrap，已被 .gitignore 的 data/ 覆盖），
不改动用户照片，不写 folder_db/global.db。
"""
import argparse
import json
import pathlib
import sys
import urllib.parse
import urllib.request

from PIL import Image

NL = chr(10)
TB = chr(9)

API = "https://api.inaturalist.org/v1/observations"
OPEN_LICENSES = {"cc0", "cc-by", "cc-by-sa"}
UA = "photo-tool-eval-bootstrap/1.0 (local development)"

# 组别 -> 学名。全部先核对过在本地 data/taxon 标签空间内（否则模型不可能给出该标签）。
TARGETS = {
    "birds": ["Passer montanus", "Pycnonotus sinensis", "Egretta garzetta", "Anas platyrhynchos"],
    "insects": ["Pieris rapae", "Papilio xuthus", "Vanessa indica", "Apis cerana"],
    "plants": ["Rosa chinensis", "Nelumbo nucifera", "Ginkgo biloba", "Lycoris radiata"],
    "fungi": ["Amanita muscaria", "Trametes versicolor", "Auricularia auricula-judae"],
    "mammals": ["Sciurus vulgaris", "Macaca mulatta", "Callosciurus erythraeus"],
}


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "application/json"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.load(response)


def candidates(species, per_species):
    """按固定排序取候选；只保留能通过全部许可/质量检查的观测。"""
    query = urllib.parse.urlencode({
        "taxon_name": species, "quality_grade": "research", "rank": "species",
        "photo_license": ",".join(sorted(OPEN_LICENSES)), "captive": "false",
        "per_page": 30, "order_by": "id", "order": "asc",
    })
    payload = fetch(API + "?" + query)
    picked = []
    for observation in payload.get("results", []):
        taxon = observation.get("taxon") or {}
        if taxon.get("name") != species or taxon.get("rank") != "species":
            continue
        if observation.get("quality_grade") != "research" or observation.get("captive"):
            continue
        # 鉴定证据：至少 2 条鉴定且一致数 >= 1，避免单人一次性的结论。
        if len(observation.get("identifications", [])) < 2:
            continue
        if observation.get("num_identification_agreements", 0) < 1:
            continue
        for photo in observation.get("photos", []):
            if photo.get("license_code") not in OPEN_LICENSES:
                continue
            picked.append({
                "observation_id": observation["id"],
                "observation_url": "https://www.inaturalist.org/observations/" + str(observation["id"]),
                "photo_id": photo["id"],
                "photo_license": photo["license_code"],
                "attribution": photo.get("attribution") or "",
                "identifications": len(observation.get("identifications", [])),
                "agreements": observation.get("num_identification_agreements", 0),
                "photo_url": (photo["url"] or "").replace("square.jpg", "large.jpg"),
                "species": species,
            })
            break  # 每个观测只用第一张合格照片，避免同一次拍摄重复入样
        if len(picked) >= per_species:
            break
    return picked


def download(url, dest):
    request = urllib.request.Request(url, headers={"User-Agent": UA})
    with urllib.request.urlopen(request, timeout=120) as response:
        payload = response.read()
    if len(payload) < 4096:
        raise RuntimeError("下载内容过小（" + str(len(payload)) + " 字节），拒绝入样")
    dest.write_bytes(payload)
    # 用真实解码确认是图片，比看魔数更可靠。
    with Image.open(dest) as image:
        image.verify()
    return len(payload)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=pathlib.Path, default=pathlib.Path("data/evaluation/bootstrap"))
    parser.add_argument("--per-species", type=int, default=2)
    args = parser.parse_args()
    if args.per_species < 1:
        parser.error("--per-species 至少为 1")
    photos = args.out / "photos"
    photos.mkdir(parents=True, exist_ok=True)
    samples, attribution, skipped = [], [], []
    for group, species_list in TARGETS.items():
        for species in species_list:
            try:
                picked = candidates(species, args.per_species)
            except Exception as error:
                skipped.append(species + ": 查询失败 " + repr(error))
                continue
            if len(picked) < args.per_species:
                skipped.append(species + ": 只找到 " + str(len(picked)) + " 张合格照片")
            for index, item in enumerate(picked):
                name = group + "-" + species.replace(" ", "_") + "-" + str(index + 1) + ".jpg"
                dest = photos / name
                try:
                    size = download(item["photo_url"], dest)
                except Exception as error:
                    skipped.append(species + ": 下载失败 " + repr(error))
                    dest.unlink(missing_ok=True)
                    continue
                samples.append({
                    "id": name[:-4],
                    "path": "photos/" + name,
                    "group": group + "/species",
                    "annotationSource": (
                        "iNaturalist Research Grade community consensus, observation "
                        + str(item["observation_id"])
                        + " (" + str(item["identifications"]) + " identifications, "
                        + str(item["agreements"]) + " agreements); NOT expert re-verified by this project"
                    ),
                    "license": item["photo_license"].upper() + " - " + item["attribution"] + " - " + item["observation_url"],
                    "negative": False,
                    "expected": [{"rank": "Species", "latinNames": [species]}],
                })
                attribution.append(TB.join([name, item["photo_license"], item["attribution"], item["observation_url"], str(size) + " bytes"]))
    if not samples:
        print("没有取得任何合格素材，未写清单", file=sys.stderr)
        return 1
    manifest = {
        "schemaVersion": 1,
        "name": "iNaturalist open-licensed bootstrap (" + str(len(samples)) + " photos)",
        "kind": "RealPhotographs",
        "samples": samples,
    }
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    (args.out / "ATTRIBUTION.txt").write_text(
        "# 第三方图片署名（CC0/CC BY/CC BY-SA，逐张来自 iNaturalist）" + NL
        + "# 本文件随素材生成，分享报告或素材时必须一并保留。" + NL
        + NL.join(attribution) + NL,
        encoding="utf-8",
    )
    (args.out / "SKIPPED.txt").write_text(NL.join(skipped) + NL, encoding="utf-8")
    print("素材 " + str(len(samples)) + " 张，写入 " + str(args.out))
    print("跳过 " + str(len(skipped)) + " 项（详见 SKIPPED.txt）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
