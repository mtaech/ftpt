#!/usr/bin/env bash
# Linux 宿主机交叉打包 Windows x64 便携包（GPUI + DirectML + ExifTool）
#
# 前置依赖（Fedora 示例）：
#   sudo dnf install -y clang lld llvm vkd3d-compiler zip
#   rustup target add x86_64-pc-windows-msvc
#   cargo install cargo-xwin
#
# 用法：
#   scripts/package-windows.sh [选项]
#
# 选项：
#   -c, --configuration <档位>  构建档，默认 release
#   -v, --version <版本号>      覆盖版本号；缺省取根 Cargo.toml 的 [workspace.package].version
#       --include-birdtrace     包含 models/birdtrace.onnx（默认随包）
#       --no-birdtrace          跳过 models/birdtrace.onnx
#       --verify-only           仅校验工具链与发布资产，不构建不打包
#   -h, --help                  显示帮助
#
# 产物：
#   dist/ftpt-<Version>-windows-x64.zip（解压即用，与 scripts/package.ps1 产出结构一致）

set -euo pipefail

die() { echo "错误：$*" >&2; exit 1; }

usage() {
    cat <<'EOF'
用法：scripts/package-windows.sh [选项]
  -c, --configuration <档位>  构建档，默认 release
  -v, --version <版本号>      覆盖版本号（缺省取根 Cargo.toml 的 workspace.version）
      --include-birdtrace     包含 models/birdtrace.onnx（默认）
      --no-birdtrace          跳过 models/birdtrace.onnx
      --verify-only           只校验工具与资产，不构建不打包
  -h, --help                  显示帮助
EOF
}

configuration="release"
version=""
include_birdtrace=1
verify_only=0

while [ $# -gt 0 ]; do
    case "$1" in
        -c|--configuration) configuration="${2:?缺少 --configuration 参数值}"; shift 2 ;;
        -v|--version)       version="${2:?缺少 --version 参数值}"; shift 2 ;;
        --include-birdtrace) include_birdtrace=1; shift ;;
        --no-birdtrace|--exclude-birdtrace) include_birdtrace=0; shift ;;
        --verify-only)      verify_only=1; shift ;;
        -h|--help)          usage; exit 0 ;;
        *)                  echo "未知参数：$1" >&2; usage; exit 2 ;;
    esac
done

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd -- "$script_dir/.." && pwd)"
manifest="$root/Cargo.toml"
target_triple="x86_64-pc-windows-msvc"

# 解析版本号
if [ -z "$version" ]; then
    version="$(python3 - "$manifest" <<'PY'
import re, sys
text = open(sys.argv[1], "r", encoding="utf-8").read()
m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', text)
if not m:
    sys.exit(1)
print(m.group(1))
PY
    )" || die "无法从 $manifest 的 [workspace.package] 解析 version"
fi

# 前置工具检查
for cmd in cargo cargo-xwin clang-cl lld-link llvm-rc vkd3d-compiler python3 zip; do
    command -v "$cmd" >/dev/null 2>&1 || die "缺少命令：$cmd"
done

# 解析 target 目录与 gpui-pre-d3d11 的 shaders.hlsl 路径
meta_info="$(python3 - "$manifest" <<'PY'
import json, subprocess, sys
raw = subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--manifest-path", sys.argv[1]],
    text=True,
)
meta = json.loads(raw)
target_dir = meta["target_directory"]
hlsl = ""
for pkg in meta.get("packages", []):
    if pkg.get("name") == "gpui-pre-d3d11":
        hlsl = pkg["manifest_path"].rsplit("/", 1)[0] + "/src/shaders.hlsl"
        break
print(target_dir)
print(hlsl)
PY
)"
target_root="$(printf '%s\n' "$meta_info" | sed -n '1p')"
hlsl_path="$(printf '%s\n' "$meta_info" | sed -n '2p')"
[ -n "$target_root" ] || die "无法解析 cargo target_directory"
[ -f "$hlsl_path" ] || die "未找到 gpui-pre-d3d11/src/shaders.hlsl：$hlsl_path"

# 资产校验（与 scripts/package.ps1 保持一致）
models_dir="$root/models"
catalog_db="$root/data/bird_catalog.db"
taxon_dir="$root/data/taxon"
notice="$root/NOTICE"
license="$root/LICENSE"
agpl="$root/LICENSE-AGPL-3.0.txt"
exiftool_win_dir="$root/local-lib/exiftool/windows"

for req in "$models_dir" "$catalog_db" "$taxon_dir" "$notice" "$license" "$agpl"; do
    [ -e "$req" ] || die "缺少发布资产：$req"
done
for tf in txt_emb_bioclip-2.npy txt_emb_bioclip-2.json zh_names.json VERSION; do
    [ -f "$taxon_dir/$tf" ] || die "data/taxon/ 缺少文件：$tf"
done
python3 - "$taxon_dir/VERSION" <<'PY'
import json, sys
v = json.load(open(sys.argv[1], "r", encoding="utf-8"))
for k in ("schema", "dim", "labels"):
    if k not in v:
        sys.exit(f"data/taxon/VERSION 缺少字段：{k}")
print(f"==> 名录子集包：schema {v['schema']} / dim {v['dim']} / labels {v['labels']}")
PY

if [ "$verify_only" -eq 1 ]; then
    echo "==> --verify-only：工具链与发布资产校验通过（version=$version）"
    exit 0
fi

# 1. 预编译 16 个 D3D11 DXBC-TPF 着色器（缓存复用，hlsl 未变时跳过）
shaders_dir="$target_root/gpui-d3d11-shaders"
mkdir -p "$shaders_dir"
hlsl_hash="$(sha256sum "$hlsl_path" | awk '{print $1}')"
hash_stamp="$shaders_dir/.hlsl.sha256"

need_shaders=1
if [ -f "$hash_stamp" ] && [ "$(cat "$hash_stamp")" = "$hlsl_hash" ]; then
    need_shaders=0
    for m in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
        if [ ! -s "$shaders_dir/${m}_vs.cso" ] || [ ! -s "$shaders_dir/${m}_ps.cso" ]; then
            need_shaders=1
            break
        fi
    done
fi

if [ "$need_shaders" -eq 1 ]; then
    echo "==> 编译 16 个 D3D11 着色器（vkd3d-compiler → $shaders_dir）"
    patched_hlsl="$shaders_dir/shaders_patched.hlsl"
    # vkd3d-compiler 1.19 暂不支持 SV_ClipDistance 语义，等效替换为 TEXCOORD0 + PS clip(input.clip_distance)
    python3 - "$hlsl_path" "$patched_hlsl" <<'PY'
import sys
src = open(sys.argv[1], "r", encoding="utf-8").read()
if "float4 clip_distance: SV_ClipDistance;" in src:
    src = src.replace(
        "float4 clip_distance: SV_ClipDistance;",
        "float4 clip_distance: TEXCOORD0;",
        1,
    )
    src = src.replace(
        "float4 monochrome_sprite_fragment(MonochromeSpriteFragmentInput input): SV_Target {\n",
        "float4 monochrome_sprite_fragment(MonochromeSpriteFragmentInput input): SV_Target {\n    clip(input.clip_distance);\n",
        1,
    )
    src = src.replace(
        "SubpixelSpriteFragmentOutput subpixel_sprite_fragment(MonochromeSpriteFragmentInput input) {\n",
        "SubpixelSpriteFragmentOutput subpixel_sprite_fragment(MonochromeSpriteFragmentInput input) {\n    clip(input.clip_distance);\n",
        1,
    )
open(sys.argv[2], "w", encoding="utf-8").write(src)
PY
    for m in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
        vkd3d-compiler -x hlsl -b dxbc-tpf -p vs_4_1 -e "${m}_vertex" --strip-debug -o "$shaders_dir/${m}_vs.cso" "$patched_hlsl"
        vkd3d-compiler -x hlsl -b dxbc-tpf -p ps_4_1 -e "${m}_fragment" --strip-debug -o "$shaders_dir/${m}_ps.cso" "$patched_hlsl"
    done
    rm -f "$patched_hlsl"
    for f in "$shaders_dir"/*.cso; do
        magic="$(head -c 4 "$f")"
        [ "$magic" = "DXBC" ] || die "着色器校验失败（非 DXBC 容器）：$f"
    done
    printf '%s\n' "$hlsl_hash" > "$hash_stamp"
else
    echo "==> 复用已缓存的 16 个 D3D11 着色器：$shaders_dir"
fi

# 2. 修复 Linux 大小写敏感下 cargo-xwin 缺少 CamelCase 导入库软链接的问题
xwin_um="${XWIN_CACHE_DIR:-$HOME/.cache/cargo-xwin}/xwin/sdk/lib/um/x86_64"
if [ -d "$xwin_um" ]; then
    [ -f "$xwin_um/directml.lib" ] && ln -sf directml.lib "$xwin_um/DirectML.lib"
    [ -f "$xwin_um/pathcch.lib" ] && ln -sf pathcch.lib "$xwin_um/PathCch.lib"
fi

# 3. 交叉编译 Windows release 二进制
echo "==> cargo xwin build --$configuration --target $target_triple -p photo-ui"
build_flag="--release"
if [ "$configuration" != "release" ]; then
    build_flag="--profile=$configuration"
fi
GPUI_SHADERS_DIR="$shaders_dir" cargo xwin build "$build_flag" --target "$target_triple" -p photo-ui --manifest-path "$manifest"

target_out="$target_root/$target_triple/$configuration"
exe="$target_out/ftpt.exe"
[ -f "$exe" ] || die "缺少构建产物：$exe"

# 4. 组装暂存目录（结构与 scripts/package.ps1 一致）
dist_dir="$root/dist"
stage_dir="$dist_dir/ftpt"
zip_path="$dist_dir/ftpt-$version-windows-x64.zip"

rm -rf "$stage_dir"
mkdir -p "$stage_dir/models" "$stage_dir/data"

cp -L "$exe" "$stage_dir/ftpt.exe"
# 收集运行时 DLL（主要是 DirectML.dll；使用 -L 解引用符号链接）
shopt -s nullglob
for dll in "$target_out"/*.dll; do
    cp -L "$dll" "$stage_dir/"
done

for onnx in "$models_dir"/*.onnx; do
    base="$(basename "$onnx")"
    if [ "$include_birdtrace" -eq 0 ] && [ "$base" = "birdtrace.onnx" ]; then
        continue
    fi
    cp -L "$onnx" "$stage_dir/models/"
done
shopt -u nullglob

cp -L "$catalog_db" "$stage_dir/data/bird_catalog.db"
cp -rL "$taxon_dir" "$stage_dir/data/taxon"
cp -L "$notice" "$stage_dir/NOTICE"
cp -L "$license" "$stage_dir/LICENSE"
cp -L "$agpl" "$stage_dir/LICENSE-AGPL-3.0.txt"

if [ -d "$exiftool_win_dir" ]; then
    mkdir -p "$stage_dir/exiftool"
    cp -rL "$exiftool_win_dir" "$stage_dir/exiftool/windows"
    [ -f "$root/local-lib/exiftool/VERSION.txt" ] && cp -L "$root/local-lib/exiftool/VERSION.txt" "$stage_dir/exiftool/"
fi

# 5. 打 zip（.onnx/.npy 已是高熵权重，使用 -n 直接存储跳过无意义压缩）
rm -f "$zip_path"
(
    cd "$dist_dir"
    zip -q -r -1 -n .onnx:.npy "$(basename "$zip_path")" "$(basename "$stage_dir")"
)

zip_size="$(du -h "$zip_path" | awk '{print $1}')"
echo ""
echo "==> 完成：$zip_path（$zip_size）"
