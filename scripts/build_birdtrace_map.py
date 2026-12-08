#!/usr/bin/env python3
"""构建 BirdTrace-FastViT-MA36-10K 的离线物种映射表 `data/taxon/birdtrace_map.json`。

将 BirdTrace 模型的 10,480 个英文俗名类目（eBird/Clements 口径）对齐到：
1. 官方 Cornell Lab eBird/Clements 分类表（拉丁学名 + 目/科/属/种七级路径）
2. 本地 `data/taxon/`（中国名录子集 Aves + `zh_names.json` + `bird_regions.json`）
3. 本地 `data/bird_catalog.db`（COL-China 动物名录中文名）

用法示例：
    python3 scripts/build_birdtrace_map.py \
        --classes /tmp/birdtrace_eval/classes.json \
        --ebird-csv /tmp/birdtrace_eval/ebird_2022.csv \
        --ebird-csv /tmp/birdtrace_eval/ebird_2023.csv \
        --ebird-csv /tmp/birdtrace_eval/ebird_2024.csv \
        --ebird-csv /tmp/birdtrace_eval/ebird_prev.csv \
        --ebird-csv /tmp/birdtrace_eval/ebird_2026.csv \
        --taxon-dir data/taxon \
        --catalog-db data/bird_catalog.db \
        --output data/taxon/birdtrace_map.json
"""

from __future__ import annotations

import argparse
import csv
import json
import re
import sqlite3
import sys
import unicodedata
from pathlib import Path

# 极少数 Clements 2025/2026 英文名改名（如 Greenlet -> Brownlet）的显式别名表
EXPLICIT_EN_ALIASES: dict[str, str] = {
    "ochrecrownedgreenlet": "ochrecrownedbrownlet",
    "paragreenlet": "parabrownlet",
    "rufousfrontedgreenlet": "rufousfrontedbrownlet",
}

# 同源拆分科组（仅在 Pass 2 兜底未命中的剩余中国鸟种时允许跨组内同科匹配）
FAMILY_SPLIT_GROUPS: dict[str, str] = {
    "Timaliidae": "babbler",
    "Leiothrichidae": "babbler",
    "Pellorneidae": "babbler",
    "Alcippeidae": "babbler",
    "Paradoxornithidae": "babbler",
    "Sylviidae": "warbler",
    "Phylloscopidae": "warbler",
    "Acrocephalidae": "warbler",
    "Cettiidae": "warbler",
    "Locustellidae": "warbler",
    "Pnoepygidae": "warbler",
    "Scotocercidae": "warbler",
    "Cisticolidae": "warbler",
    "Muscicapidae": "thrush_flycatcher",
    "Turdidae": "thrush_flycatcher",
}


def family_group(family: str) -> str:
    return FAMILY_SPLIT_GROUPS.get(family, family)


def norm_compact(text: str) -> str:
    text = unicodedata.normalize("NFKD", text).encode("ascii", "ignore").decode("ascii")
    return re.sub(r"[^a-z]", "", text.lower())


def stem_epithet(epithet: str) -> str:
    ep = epithet.lower().strip()
    for suf in (
        "iensis",
        "ensis",
        "ianus",
        "iana",
        "ianum",
        "inus",
        "ina",
        "inum",
        "atus",
        "ata",
        "atum",
        "osus",
        "osa",
        "osum",
        "us",
        "a",
        "um",
        "is",
        "e",
    ):
        if len(ep) > len(suf) + 3 and ep.endswith(suf):
            return ep[: -len(suf)]
    return ep


def extract_binomial(path: list[str]) -> str:
    genus = path[5] if len(path) > 5 else ""
    sp = path[6] if len(path) > 6 else ""
    toks = sp.split()
    if len(toks) >= 2 and toks[0][0].isupper():
        return f"{toks[0]} {toks[1]}"
    if toks:
        return f"{genus} {toks[0]}".strip()
    return genus


def load_ebird_csvs(csv_paths: list[Path]):
    """按时间顺序加载多版 eBird/Clements CSV，返回：
    - by_en: norm_compact(en) -> (prio, sci, en, order, family, category, code)
    - code_scis: species_code -> set[sci_name]（用于跨年属名拆分同物异名桥接）
    - code_latest: species_code -> (sci, en, order, family, category)
    """
    by_en: dict[str, tuple[int, str, str, str, str, str, str]] = {}
    code_scis: dict[str, set[str]] = {}
    code_latest: dict[str, tuple[str, str, str, str, str]] = {}

    prio_map = {"species": 3, "domestic": 2, "hybrid": 1, "issf": 0}

    for path in csv_paths:
        with path.open("r", encoding="utf-8-sig", newline="") as f:
            reader = csv.DictReader(f)
            headers = set(reader.fieldnames or [])
            name_col = "primary_com_name" if "primary_com_name" in headers else "common_name"
            sci_col = "sci_name" if "sci_name" in headers else "scientific_name"
            order_col = "order1" if "order1" in headers else "order"
            fam_col = "family"
            cat_col = "category"
            code_col = "species_code"

            for row in reader:
                cat = (row.get(cat_col) or "").strip()
                if cat not in prio_map:
                    continue
                en = (row.get(name_col) or "").strip()
                sci = (row.get(sci_col) or "").strip()
                order = (row.get(order_col) or "").strip()
                fam = (row.get(fam_col) or "").split("(")[0].strip()
                code = (row.get(code_col) or "").strip()
                if not en or not sci:
                    continue

                if code:
                    code_scis.setdefault(code, set()).add(sci)
                    if cat in ("species", "domestic", "hybrid"):
                        code_latest[code] = (sci, en, order, fam, cat)

                key = norm_compact(en)
                prio = prio_map[cat]
                prev = by_en.get(key)
                if prev is None or prio >= prev[0]:
                    by_en[key] = (prio, sci, en, order, fam, cat, code)

    return by_en, code_scis, code_latest


def load_local_assets(taxon_dir: Path, catalog_db: Path):
    labels_path = taxon_dir / "txt_emb_bioclip-2.json"
    zh_path = taxon_dir / "zh_names.json"
    regions_path = taxon_dir / "bird_regions.json"

    zh_names: dict[str, str] = json.loads(zh_path.read_text(encoding="utf-8")) if zh_path.exists() else {}
    bird_regions: dict[str, dict[str, int]] = (
        json.loads(regions_path.read_text(encoding="utf-8")) if regions_path.exists() else {}
    )

    cat_cn: dict[str, str] = {}
    if catalog_db.exists():
        conn = sqlite3.connect(str(catalog_db))
        try:
            for latin, cn in conn.execute(
                "SELECT latin_name, cn_name FROM animal_info WHERE latin_name IS NOT NULL AND latin_name != ''"
            ):
                if cn and (latin not in cat_cn or not cat_cn[latin]):
                    cat_cn[latin] = cn.strip()
        finally:
            conn.close()

    local_aves_by_latin: dict[str, tuple[list[str], str]] = {}
    local_by_fgrp_ep: dict[tuple[str, str], list[str]] = {}
    local_by_en: dict[str, str] = {}

    if labels_path.exists():
        labels = json.loads(labels_path.read_text(encoding="utf-8"))
        for path, common in labels:
            if len(path) >= 7 and path[2] == "Aves":
                sci = extract_binomial(path)
                if not sci:
                    continue
                local_aves_by_latin[sci] = (path, common or "")
                fam = path[4]
                ep = sci.split()[-1] if " " in sci else ""
                if fam and ep:
                    local_by_fgrp_ep.setdefault((family_group(fam), stem_epithet(ep)), []).append(sci)
                if common:
                    for variant in (
                        common,
                        common.replace("Grey", "Gray").replace("grey", "gray"),
                    ):
                        k = norm_compact(variant)
                        if k:
                            local_by_en.setdefault(k, sci)

    return zh_names, bird_regions, cat_cn, local_aves_by_latin, local_by_fgrp_ep, local_by_en


def resolve_cn(
    zh_names: dict[str, str],
    cat_cn: dict[str, str],
    sci_candidates: list[str],
    genus: str,
    family: str,
) -> tuple[str, str]:
    for sci in sci_candidates:
        v = zh_names.get(sci) or cat_cn.get(sci)
        if v:
            return v, "species"
    if genus:
        v = zh_names.get(genus)
        if v:
            return v, "genus"
    if family:
        v = zh_names.get(family)
        if v:
            return v, "family"
    return "", "missing"


def main() -> int:
    parser = argparse.ArgumentParser(description="构建 BirdTrace 离线物种映射表")
    parser.add_argument("--classes", type=Path, required=True, help="BirdTrace classes.json 路径")
    parser.add_argument(
        "--ebird-csv",
        type=Path,
        action="append",
        required=True,
        help="Cornell eBird/Clements CSV 路径（可重复传入多版本，按由旧到新顺序）",
    )
    parser.add_argument("--taxon-dir", type=Path, default=Path("data/taxon"), help="本地 taxon 目录")
    parser.add_argument("--catalog-db", type=Path, default=Path("data/bird_catalog.db"), help="本地名录库路径")
    parser.add_argument(
        "--output",
        type=Path,
        default=Path("data/taxon/birdtrace_map.json"),
        help="输出 JSON 路径",
    )
    args = parser.parse_args()

    classes = json.loads(args.classes.read_text(encoding="utf-8"))
    by_en, code_scis, code_latest = load_ebird_csvs(args.ebird_csv)
    (
        zh_names,
        bird_regions,
        cat_cn,
        local_aves_by_latin,
        local_by_fgrp_ep,
        local_by_en,
    ) = load_local_assets(args.taxon_dir, args.catalog_db)

    # Pass 1：解析 eBird/Clements 学名、科属路径，并先完成精确学名 / 同 species_code 历史学名的本地对齐
    parsed: list[dict | None] = []
    mapped = 0
    unmapped: list[str] = []
    hybrids = 0
    claimed_local: set[str] = set()

    for idx, item in enumerate(classes):
        assert int(item["index"]) == idx, f"classes.json 下标错位: expected {idx}, got {item['index']}"
        raw_name = item["species_name"]
        key = norm_compact(raw_name)
        key_resolved = EXPLICIT_EN_ALIASES.get(key, key)

        rec = by_en.get(key_resolved)
        is_hybrid = "_x_" in raw_name.lower() or "hybrid" in raw_name.lower()

        if rec is None:
            unmapped.append(raw_name)
            parsed.append(None)
            continue

        mapped += 1
        _, sci, en, order, family, cat, code = rec
        if cat == "hybrid":
            is_hybrid = True
        if is_hybrid:
            hybrids += 1

        latest = code_latest.get(code)
        if latest and not is_hybrid:
            sci_latest, en_latest, order_latest, fam_latest, _ = latest
            if order_latest:
                order = order_latest
            if fam_latest:
                family = fam_latest
            hist_scis = sorted(code_scis.get(code, set()))
            sci_candidates = [sci_latest] + [s for s in ([sci] + hist_scis) if s != sci_latest]
            sci = sci_latest
            en = en_latest
        else:
            hist_scis = sorted(code_scis.get(code, set()))
            sci_candidates = [sci] + [s for s in hist_scis if s != sci]

        matched_local: str | None = None
        if not is_hybrid:
            for cand in sci_candidates:
                if cand in bird_regions or cand in local_aves_by_latin:
                    matched_local = cand
                    claimed_local.add(cand)
                    break

        parsed.append(
            {
                "key": key,
                "sci": sci,
                "en": en,
                "order": order,
                "family": family,
                "is_hybrid": is_hybrid,
                "sci_candidates": sci_candidates,
                "matched_local": matched_local,
            }
        )

    # Pass 2：仅对 Pass 1 尚未被认领的本地中国鸟（多为属名拆分或科拆分异名），用同科组+词干种加词或英文名桥接
    for rec in parsed:
        if rec is None or rec["is_hybrid"] or rec["matched_local"] is not None:
            continue
        sci = rec["sci"]
        family = rec["family"]
        key = rec["key"]
        matched: str | None = None

        if " " in sci and family:
            ep = sci.split()[-1]
            unclaimed = [
                cand
                for cand in local_by_fgrp_ep.get((family_group(family), stem_epithet(ep)), [])
                if cand not in claimed_local
            ]
            if len(unclaimed) == 1:
                matched = unclaimed[0]

        if matched is None:
            en_hit = local_by_en.get(key)
            if en_hit and en_hit not in claimed_local:
                matched = en_hit

        if matched is not None:
            rec["matched_local"] = matched
            claimed_local.add(matched)

    entries: list[dict | None] = []
    in_china_total = 0
    cn_species_china = 0
    cn_species_all = 0
    br_covered: set[str] = set()
    local_covered: set[str] = set()

    for rec in parsed:
        if rec is None:
            entries.append(None)
            continue

        sci = rec["sci"]
        en = rec["en"]
        order = rec["order"]
        family = rec["family"]
        is_hybrid = rec["is_hybrid"]
        sci_candidates = list(rec["sci_candidates"])
        matched_local = rec["matched_local"]

        in_china = bool(matched_local) and not is_hybrid
        region_key = None
        if matched_local:
            if matched_local != sci:
                sci_candidates.insert(1, matched_local)
            if matched_local in bird_regions:
                br_covered.add(matched_local)
                if matched_local != sci:
                    region_key = matched_local
            if matched_local in local_aves_by_latin:
                local_covered.add(matched_local)
                if region_key is None and matched_local != sci and matched_local in cat_cn:
                    region_key = matched_local

        parts = sci.split()
        genus = parts[0] if len(parts) >= 1 and not is_hybrid else ""
        epithet = parts[1] if len(parts) >= 2 and not is_hybrid else ""

        cn, cn_level = resolve_cn(zh_names, cat_cn, sci_candidates, genus, family)
        if cn_level == "species":
            cn_species_all += 1
        if in_china:
            in_china_total += 1
            if cn_level == "species":
                cn_species_china += 1

        ranks = ["Animalia", "Chordata", "Aves", order, family, genus, epithet]
        entry: dict = {
            "latin": sci,
            "en": en,
            "cn": cn,
            "cn_level": cn_level,
            "ranks": ranks,
            "in_china": in_china,
        }
        if region_key:
            entry["region_key"] = region_key
        if is_hybrid:
            entry["hybrid"] = True
        entries.append(entry)

    payload = {
        "schema": 1,
        "model": "BirdTrace-FastViT-MA36-10K",
        "num_classes": len(classes),
        "entries": entries,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(payload, ensure_ascii=False, separators=(",", ":")),
        encoding="utf-8",
    )

    size_kb = args.output.stat().st_size / 1024.0
    print(f"已写出: {args.output} ({size_kb:.1f} KB)")
    print(f"总类别映射: {mapped}/{len(classes)} ({mapped / len(classes) * 100:.2f}%), 未映射: {len(unmapped)}, 杂交种: {hybrids}")
    print(f"全部有中文种名: {cn_species_all}/{len(classes)}")
    print(f"中国鸟标记: {in_china_total} 类（其中有中文种名 {cn_species_china}/{in_china_total}）")
    if local_aves_by_latin:
        print(
            f"覆盖本地 taxon Aves: {len(local_covered)}/{len(local_aves_by_latin)} "
            f"({len(local_covered) / len(local_aves_by_latin) * 100:.1f}%)"
        )
    if bird_regions:
        print(
            f"覆盖 bird_regions.json: {len(br_covered)}/{len(bird_regions)} "
            f"({len(br_covered) / len(bird_regions) * 100:.1f}%)"
        )
    if unmapped:
        print("未映射条目:", unmapped[:20])
    return 0


if __name__ == "__main__":
    sys.exit(main())
