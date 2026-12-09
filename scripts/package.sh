#!/usr/bin/env bash
# 发布打包（GPUI 版 / Linux）：cargo release → 收集 ftpt + 模型 + 名录库 → tar.gz / AppImage
#
# 用法：
#   scripts/package.sh [选项]
#
# 选项：
#   -c, --configuration <档位>  构建档，默认 release
#   -v, --version <版本号>      覆盖版本号；缺省取根 Cargo.toml 的 [workspace.package].version
#   -f, --format <格式>         打包格式：tar（默认，兼容历史行为）| appimage | all
#       --appimage              --format appimage 的快捷参数
#       --comp <算法>           AppImage SquashFS 压缩算法：zstd（默认，level 3，适配大 .onnx/.npy）| gzip | xz
#       --appdir-only           仅生成并自检 dist/ftpt.AppDir，不调用 appimagetool
#       --include-birdtrace     显式启用 models/birdtrace.onnx（CC BY-NC 4.0，现已默认随包；保留参数向后兼容）
#       --no-birdtrace          跳过 models/birdtrace.onnx（仅按全物种 BioCLIP 2 打包）
#       --verify-only           只做「资产/工具/版本校验 + 打印清单」，不构建、不拷贝、不打包
#   -h, --help                  显示帮助
#
# 环境变量：
#   APPIMAGETOOL                指定 appimagetool 可执行文件路径（覆盖自动探测）
#   APPIMAGE_RUNTIME_FILE       指定离线 AppImage type2 runtime 文件（透传 --runtime-file）
#   ARCH                        AppImage 目标架构，默认 $(uname -m)（如 x86_64）
#
# 产物：
#   - tar:      dist/ftpt-<Version>-linux-x64.tar.gz（解压即用便携目录）
#   - appimage: dist/ftpt-<Version>-<Arch>.AppImage（单文件跨发行版包；工作目录 dist/ftpt.AppDir）
#
# 运行时读写分离（兼容 AppImage 只读 SquashFS 挂载）：
#   - 只读资产留在包内（AppDir/usr/share/ftpt/）：models/、data/bird_catalog.db、data/taxon/、exiftool/linux/
#   - 可写状态统一落在用户配置目录（~/.config/pt/，遵循 PHOTO_CONFIG_DIR / XDG_CONFIG_HOME）：
#     config.toml、logs/、global.db、import_ledger.db、import-thumbs/
#   - 桌面集成与持久化图标自动写入 ${XDG_DATA_HOME:-~/.local/share}/{applications/ftpt.desktop,icons/hicolor/}
#     （AppImage 模式下 Exec= 指向真实 $APPIMAGE，Icon=ftpt，绝不引用临时 /tmp/.mount_*）
#
# 与 scripts/package.ps1（Windows 包）的差异：
#   - 二进制名 ftpt（无 .exe）；支持 tar.gz 与 AppImage 两种 Linux 发行格式
#   - 无 DirectML.dll：Linux 上 onnxruntime 静态链接进 exe
#   - exiftool 只带 linux/ 子目录（纯 Perl 脚本，系统 perl 执行）
#   - AppImage 模式下自动通过 ldd 收集非基础动态依赖（如 libgomp、libxkbcommon 等）到
#     AppDir/usr/lib/，严格遵循 AppImage excludelist 排除宿主核心 C/C++ 与图形栈，并用 patchelf 设 RPATH
#
# 注意：与 package.ps1 一样，本脚本是仓库「无构建脚本」约定的唯一有意例外
# （仅发布打包，构建/测试仍纯 cargo），见 docs/adr/0003-recognition-subsystem.md。

set -euo pipefail

die() { echo "错误：$*" >&2; exit 1; }

usage() {
    cat <<'EOF'
用法：scripts/package.sh [选项]
  -c, --configuration <档位>  构建档，默认 release
  -v, --version <版本号>      覆盖版本号（缺省取根 Cargo.toml 的 workspace.version）
  -f, --format <格式>         打包格式：tar（默认）| appimage | windows | all
      --appimage              等同于 --format appimage
      --windows               等同于 --format windows（Linux 下 via cargo-xwin 交叉打包 Win x64 zip）
      --comp <算法>           AppImage 压缩算法：zstd（默认）| gzip | xz
      --appdir-only           仅生成并自检 dist/ftpt.AppDir，不封装 .AppImage
      --include-birdtrace     显式包含 models/birdtrace.onnx（现已默认随包，保留兼容）
      --no-birdtrace          跳过 models/birdtrace.onnx（仅用 BioCLIP 2 打包）
      --verify-only           只校验资产/工具与版本、打印清单，不构建不打包
  -h, --help                  显示帮助

环境变量：
  APPIMAGETOOL                覆盖 appimagetool 路径
  APPIMAGE_RUNTIME_FILE       指定本地 type2 runtime 文件（离线打包）
  ARCH                        目标架构（默认 $(uname -m)）
EOF
}

configuration="release"
version=""
format="tar"
comp="zstd"
appdir_only=0
include_birdtrace=1
verify_only=0

while [ $# -gt 0 ]; do
    case "$1" in
        -c|--configuration) configuration="${2:?缺少 --configuration 参数值}"; shift 2 ;;
        -v|--version)       version="${2:?缺少 --version 参数值}"; shift 2 ;;
        -f|--format)        format="${2:?缺少 --format 参数值}"; shift 2 ;;
        --appimage)         format="appimage"; shift ;;
        --windows)          format="windows"; shift ;;
        --comp)             comp="${2:?缺少 --comp 参数值}"; shift 2 ;;
        --appdir-only)      appdir_only=1; shift ;;
        --include-birdtrace) include_birdtrace=1; shift ;;
        --no-birdtrace|--exclude-birdtrace) include_birdtrace=0; shift ;;
        --verify-only)      verify_only=1; shift ;;
        -h|--help)          usage; exit 0 ;;
        *)                  echo "未知参数：$1" >&2; usage; exit 2 ;;
    esac
done

case "$format" in
    tar|appimage|windows|all) ;;
    *) die "不支持的 --format：$format（可选：tar | appimage | windows | all）" ;;
esac

if [ "$format" = "windows" ]; then
    win_script="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/package-windows.sh"
    [ -x "$win_script" ] || die "缺少 Windows 交叉打包脚本：$win_script"
    win_args=(-c "$configuration")
    [ -n "$version" ] && win_args+=(-v "$version")
    if [ "$include_birdtrace" -eq 1 ]; then
        win_args+=(--include-birdtrace)
    else
        win_args+=(--no-birdtrace)
    fi
    [ "$verify_only" -eq 1 ] && win_args+=(--verify-only)
    exec "$win_script" "${win_args[@]}"
fi

case "$comp" in
    zstd|gzip|xz) ;;
    *) die "不支持的 --comp：$comp（可选：zstd | gzip | xz）" ;;
esac

need_tar=0
need_appimage=0
case "$format" in
    tar)      need_tar=1 ;;
    appimage) need_appimage=1 ;;
    all)      need_tar=1; need_appimage=1 ;;
esac

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
manifest="$root/Cargo.toml"
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) exe_name="ftpt.exe" ;;
    *)                    exe_name="ftpt" ;;
esac
arch="${ARCH:-$(uname -m)}"
dist_dir="$root/dist"
stage_dir="$dist_dir/ftpt"
appdir="$dist_dir/ftpt.AppDir"
appstream_id="io.github.mtaech.ftpt"

# target 目录以 cargo 为准（本机可在 ~/.cargo/config.toml 里改到仓库外）
target_dir=$(cargo metadata --format-version 1 --no-deps --manifest-path "$manifest" \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' 2>/dev/null \
    || cargo metadata --format-version 1 --no-deps --manifest-path "$manifest" \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
target_dir="$target_dir/$configuration"

# 版本号：默认取根 Cargo.toml 的 [workspace.package].version，可用 -v/--version 覆盖
if [ -z "$version" ]; then
    version=$(awk '
        /^\[workspace\.package\]/ { inws = 1; next }
        /^\[/                     { inws = 0 }
        inws && $0 ~ /^version[[:space:]]*=/ {
            sub(/^version[[:space:]]*=[[:space:]]*"/, ""); sub(/".*$/, ""); print; exit
        }
    ' "$manifest")
    [ -n "$version" ] || die "无法从 $manifest 的 [workspace.package] 解析 version，请用 -v/--version 指定"
fi
archive_path="$dist_dir/ftpt-$version-linux-x64.tar.gz"
appimage_path="$dist_dir/ftpt-$version-$arch.AppImage"

# 探测 appimagetool：APPIMAGETOOL 优先 → PATH → ~/.local/bin/appimagetool
find_appimagetool() {
    if [ -n "${APPIMAGETOOL:-}" ]; then
        if [ -x "$APPIMAGETOOL" ]; then
            echo "$APPIMAGETOOL"
            return 0
        fi
        die "环境变量 APPIMAGETOOL 指定的路径不存在或不可执行：$APPIMAGETOOL"
    fi
    local cand
    for cand in appimagetool "appimagetool-${arch}.AppImage" appimagetool-x86_64.AppImage; do
        if command -v "$cand" >/dev/null 2>&1; then
            command -v "$cand"
            return 0
        fi
    done
    if [ -x "$HOME/.local/bin/appimagetool" ]; then
        echo "$HOME/.local/bin/appimagetool"
        return 0
    fi
    return 1
}

# AppImage excludelist：绝不打包宿主核心 C/C++ 运行时、图形/窗口栈、字体栈与系统底层库，
# 避免跨发行版 GL/Vulkan/Wayland/X11/glibc ABI 冲突（参考 AppImageCommunity excludelist）。
is_excluded_lib() {
    local name="$1"
    case "$name" in
        linux-vdso.so*|linux-gate.so*|ld-linux*.so*) return 0 ;;
        # glibc 与核心 C/C++ 运行时
        libc.so.*|libm.so.*|libdl.so.*|libpthread.so.*|librt.so.*|libresolv.so.*) return 0 ;;
        libnsl.so.*|libnss_*.so*|libutil.so.*|libcrypt.so.*|libanl.so.*) return 0 ;;
        libBrokenLocale.so.*|libcidn.so.*|libthread_db.so.*) return 0 ;;
        libstdc++.so.*|libgcc_s.so.*) return 0 ;;
        # 图形驱动 / OpenGL / EGL / Vulkan / DRM / Wayland
        libGL.so.*|libGLX.so.*|libGLdispatch.so.*|libOpenGL.so.*) return 0 ;;
        libEGL.so.*|libGLES*.so.*|libvulkan.so.*) return 0 ;;
        libdrm.so.*|libdrm_*.so.*|libgbm.so.*|libwayland-*.so.*) return 0 ;;
        # X11 / XCB 栈
        libX11.so.*|libX11-xcb.so.*|libXau.so.*|libXdmcp.so.*|libXext.so.*) return 0 ;;
        libXrender.so.*|libXfixes.so.*|libXi.so.*|libXrandr.so.*|libXcursor.so.*) return 0 ;;
        libXinerama.so.*|libXcomposite.so.*|libXdamage.so.*|libXxf86vm.so.*|libXss.so.*) return 0 ;;
        libICE.so.*|libSM.so.*|libxcb.so.*|libxcb-*.so.*) return 0 ;;
        # 字体与 2D 排版栈
        libfontconfig.so.*|libfreetype.so.*|libharfbuzz*.so.*|libfribidi.so.*|libthai.so.*) return 0 ;;
        libpango*.so.*|libcairo*.so.*) return 0 ;;
        # 音频 / D-Bus / systemd / GLib / 通用基础压缩与系统库
        libasound.so.*|libjack.so.*|libpipewire*.so.*|libpulse*.so.*) return 0 ;;
        libdbus-1.so.*|libsystemd.so.*|libudev.so.*) return 0 ;;
        libglib-2.0.so.*|libgobject-2.0.so.*|libgio-2.0.so.*|libgmodule-2.0.so.*|libgthread-2.0.so.*) return 0 ;;
        libz.so.*|libexpat.so.*|libuuid.so.*|libgpg-error.so.*|libgmp.so.*) return 0 ;;
        libcom_err.so.*|libkeyutils.so.*|libkrb5*.so.*|libk5crypto.so.*|libgssapi_krb5.so.*) return 0 ;;
        libselinux.so.*|libpcre*.so.*|libffi.so.*|libmount.so.*|libblkid.so.*|libcap.so.*) return 0 ;;
        liblzma.so.*|libzstd.so.*|libbz2.so.*) return 0 ;;
        *) return 1 ;;
    esac
}

# 生成纯 Python 标准库占位 PNG（仅在仓库缺少 icon.png 且无 SVG 时兜底使用）
generate_fallback_png() {
    local dst="$1"
    local size="${2:-256}"
    if command -v python3 >/dev/null 2>&1; then
        python3 - "$dst" "$size" <<'PYEOF'
import math, struct, sys, zlib

out_path = sys.argv[1]
sz = int(sys.argv[2])
cx = cy = (sz - 1) / 2.0
rows = []
for y in range(sz):
    row = bytearray([0])
    for x in range(sz):
        dx, dy = (x - cx) / (sz / 2.0), (y - cy) / (sz / 2.0)
        r = math.hypot(dx, dy)
        # 深炭灰圆角暗房底 + 光学镜头环 + 琥珀对焦点
        ax, ay = abs(dx), abs(dy)
        inside = (ax <= 0.88 and ay <= 0.88) and (
            ax <= 0.56 or ay <= 0.56 or math.hypot(ax - 0.56, ay - 0.56) <= 0.32
        )
        if not inside:
            row.extend((0, 0, 0, 0))
        elif r < 0.24:
            row.extend((22, 163, 218, 255))
        elif r < 0.54:
            row.extend((32, 39, 52, 255))
        elif r < 0.60:
            row.extend((100, 116, 139, 255))
        elif math.hypot(dx - 0.52, dy + 0.52) < 0.06:
            row.extend((245, 158, 11, 255))
        else:
            row.extend((22, 26, 35, 255))
    rows.append(bytes(row))

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

ihdr = struct.pack(">IIBBBBB", sz, sz, 8, 6, 0, 0, 0)
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(b"".join(rows), 6)) + chunk(b"IEND", b"")
with open(out_path, "wb") as fp:
    fp.write(png)
PYEOF
    elif command -v magick >/dev/null 2>&1; then
        magick -size "${size}x${size}" xc:'#161a23' "PNG32:$dst"
    else
        die "仓库缺少 icon.png，且系统缺少 python3/magick 无法生成占位图标"
    fi
}

# 将源图标缩放到指定正方形尺寸（优先 magick/convert，其次 PIL，最后原样拷贝）
resize_png_icon() {
    local src="$1"
    local dst="$2"
    local sz="$3"
    mkdir -p "$(dirname "$dst")"
    if command -v magick >/dev/null 2>&1; then
        magick "$src" -filter Lanczos -resize "${sz}x${sz}!" "PNG32:$dst"
    elif command -v convert >/dev/null 2>&1; then
        convert "$src" -filter Lanczos -resize "${sz}x${sz}!" "PNG32:$dst"
    elif command -v python3 >/dev/null 2>&1 && python3 -c 'import PIL' 2>/dev/null; then
        python3 - "$src" "$dst" "$sz" <<'PYEOF'
import sys
from PIL import Image
im = Image.open(sys.argv[1]).convert("RGBA")
im = im.resize((int(sys.argv[3]), int(sys.argv[3])), Image.Resampling.LANCZOS)
im.save(sys.argv[2], format="PNG")
PYEOF
    else
        cp -p "$src" "$dst"
    fi
}

# 0. 前置检查
command -v cargo >/dev/null 2>&1 || die "缺少命令：cargo（请安装 Rust 工具链）"

# 1. Rust 构建（--verify-only 跳过：校验不需要产物，除非产物已存在）
if [ "$verify_only" -eq 1 ]; then
    echo "==> --verify-only：跳过 cargo build / 拷贝 / 打包，只做资产、工具与版本校验（format=$format）"
else
    echo "==> cargo build --$configuration -p photo-ui"
    cargo build --"$configuration" -p photo-ui --manifest-path "$manifest" || die "cargo build 失败"
fi

# 2. 资产检查（缺失即失败，不打残缺包）
exe="$target_dir/$exe_name"
models_dir="$root/models"
catalog_db="$root/data/bird_catalog.db"
taxon_dir="$root/data/taxon"
notice="$root/NOTICE"
agpl="$root/LICENSE-AGPL-3.0.txt"
icon_png="$root/icon.png"
icon_svg="$root/assets/ftpt.svg"

for required in "$models_dir" "$catalog_db" "$taxon_dir" "$notice" "$agpl" "$root/LICENSE"; do
    [ -e "$required" ] || die "缺少发布资产：$required（模型放 models/，名录库 data/bird_catalog.db，名录子集包 data/taxon/，署名 NOTICE）"
done
if [ ! -f "$exe" ]; then
    if [ "$verify_only" -eq 1 ]; then
        echo "==> 提示：产物尚不存在（$exe）；--verify-only 下允许（未构建）"
    else
        die "缺少构建产物：$exe"
    fi
fi

taxon_missing=""
for f in "txt_emb_bioclip-2.npy" "txt_emb_bioclip-2.json" "zh_names.json" "VERSION"; do
    [ -f "$taxon_dir/$f" ] || taxon_missing="$taxon_missing $f"
done
[ -z "$taxon_missing" ] || die "data/taxon/ 缺少文件：$taxon_missing（用 bioclip_demo/data/build_taxon_pack.py 重建）"

# VERSION 是名录子集包的版本卡（schema/dim/labels）；dim 与识别代码常量不符时识别必错，先拦下
taxon_version_file="$taxon_dir/VERSION"
if command -v python3 >/dev/null 2>&1; then
    python3 - "$taxon_version_file" <<'PYEOF' || die "data/taxon/VERSION 校验失败"
import json, sys
with open(sys.argv[1], encoding="utf-8") as fp:
    d = json.load(fp)
missing = [k for k in ("schema", "dim", "labels") if d.get(k) is None]
if missing:
    print("data/taxon/VERSION 缺少字段：" + ", ".join(missing), file=sys.stderr)
    sys.exit(1)
print(f"==> 名录子集包：schema {d['schema']} / dim {d['dim']} / labels {d['labels']}")
PYEOF
else
    for key in schema dim labels; do
        grep -q "\"$key\"" "$taxon_version_file" || die "data/taxon/VERSION 缺少字段：$key"
    done
    echo "==> 名录子集包：未装 python3，仅做 VERSION 键存在性检查"
fi

if [ -f "$models_dir/bird_det.onnx" ]; then
    echo "==> 专职鸟类检测模型：models/bird_det.onnx 已就绪（随包分发）"
else
    echo "==> 专职鸟类检测模型：无 models/bird_det.onnx（可选，缺失 = 仅用 org_det.onnx 通用检测）"
fi

if [ -f "$models_dir/birdtrace.onnx" ]; then
    if [ "$include_birdtrace" -eq 1 ]; then
        echo "==> 专职鸟类分类模型：models/birdtrace.onnx 已默认随包（⚠️ CC BY-NC 4.0，仅限非商业分发；传 --no-birdtrace 可跳过）"
    else
        echo "==> 专职鸟类分类模型：已按 --no-birdtrace 跳过 models/birdtrace.onnx"
    fi
else
    echo "==> 专职鸟类分类模型：无 models/birdtrace.onnx（可选外挂，缺失 = 全部物种走 BioCLIP 2）"
fi

if [ -f "$taxon_dir/birdtrace_map.json" ]; then
    echo "==> 鸟种分类映射表：data/taxon/birdtrace_map.json 已就绪（随包分发，用户放入 models/birdtrace.onnx 即生效）"
fi

if [ -f "$taxon_dir/bird_regions.json" ]; then
    echo "==> 地区过滤资产：data/taxon/bird_regions.json 已就绪（随包分发）"
else
    echo "==> 地区过滤资产：无 bird_regions.json（可选，缺失 = 识别不做地区过滤）"
fi

# 产物存在时盘点动态依赖（--verify-only 与正式构建都跑）
check_dynamic_deps() {
    local bin="$1"
    echo "==> 动态依赖盘点（ldd $(basename "$bin")）"
    local ldd_out notable max_glibc
    ldd_out=$(ldd "$bin" 2>/dev/null || true)
    if echo "$ldd_out" | grep -q 'not found' && [ -d "$root/local-lib" ]; then
        ldd_out=$(LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$root/local-lib" ldd "$bin" 2>/dev/null || true)
    fi
    notable=$(echo "$ldd_out" | awk '{print $1}' | grep -Ei 'raw|gomp|onnxruntime|lcms2|jpeg|xkbcommon' | sort -u || true)
    if [ -n "$notable" ]; then
        echo "    非核心动态依赖："
        echo "$notable" | sed 's/^/      - /'
        if [ "$need_appimage" -eq 1 ]; then
            echo "      （AppImage 模式将按 excludelist 自动把上述非宿主核心/图形栈运行库收集进 usr/lib/）"
        fi
    else
        echo "    无外部动态库依赖（RAW 解码由纯 Rust FlashRaw 静态编译，onnxruntime 已静态链接）"
    fi
    if command -v readelf >/dev/null 2>&1; then
        max_glibc=$(readelf -V "$bin" 2>/dev/null | grep -oE 'GLIBC_[0-9.]+' | sort -uV | tail -n 1 || true)
        if [ -n "$max_glibc" ]; then
            echo "    构建产物最高 GLIBC 符号版本：$max_glibc（跨旧发行版发布建议在较低 glibc 构建机编译）"
        fi
    fi
}

# AppImage 工具链探测汇报
check_appimage_tools() {
    echo "==> AppImage 工具链检查："
    local tool=""
    if tool=$(find_appimagetool 2>/dev/null); then
        echo "    appimagetool          : $tool"
    else
        echo "    appimagetool          : 未安装（可设 APPIMAGETOOL=/path/to/appimagetool 或下载官方 continuous build；无该工具时仍可用 --appdir-only 生成并自检 AppDir）"
    fi
    local opt_cmd
    for opt_cmd in patchelf desktop-file-validate appstreamcli magick; do
        if command -v "$opt_cmd" >/dev/null 2>&1; then
            printf "    %-22s: %s\n" "$opt_cmd" "$(command -v "$opt_cmd")"
        else
            printf "    %-22s: 未安装（可选）\n" "$opt_cmd"
        fi
    done
    if [ -n "${APPIMAGE_RUNTIME_FILE:-}" ]; then
        echo "    APPIMAGE_RUNTIME_FILE : $APPIMAGE_RUNTIME_FILE"
    fi
}

# --verify-only：只校验、打清单，不构建不拷贝不打包
if [ "$verify_only" -eq 1 ]; then
    echo ""
    echo "==> 版本：$version · 架构：$arch · 格式：$format（AppImage 压缩：$comp）"
    echo "==> 校验通过，将要打进去的内容："
    echo "    $exe_name（cargo build --$configuration -p photo-ui 产物）"
    for onnx in "$models_dir"/*.onnx; do
        [ -e "$onnx" ] || continue
        if [ "$(basename "$onnx")" = "birdtrace.onnx" ] && [ "$include_birdtrace" -eq 0 ]; then
            continue
        fi
        echo "    models/$(basename "$onnx")"
    done
    echo "    data/bird_catalog.db"
    find "$taxon_dir" -maxdepth 1 -type f -printf '    data/taxon/%f\n' | sort
    echo "    NOTICE / LICENSE / LICENSE-AGPL-3.0.txt"
    if [ -f "$icon_png" ]; then
        echo "    icon.png（应用主图标，AppImage 同步派生 hicolor/{48,128,256,512} + ftpt.png + .DirIcon）"
    else
        echo "    （未检测到仓库根 icon.png：AppImage 将自动生成 256x256 占位图标，放入仓库根 icon.png 即可替换）"
    fi
    if [ -f "$icon_svg" ]; then
        echo "    assets/ftpt.svg（矢量源图标，写入 hicolor/scalable/apps/ftpt.svg）"
    fi
    if [ -d "$root/local-lib/exiftool/linux" ]; then
        echo "    exiftool/linux/（ExifTool 运行时，系统 perl 执行）"
    else
        echo "    （无 exiftool：运行时回退 PATH，目标机器需自装 exiftool）"
    fi
    if [ "$need_appimage" -eq 1 ]; then
        echo "    AppImage 元数据：AppRun / ${appstream_id}.desktop / usr/share/metainfo/${appstream_id}.appdata.xml"
        check_appimage_tools
    fi
    if [ -f "$exe" ]; then check_dynamic_deps "$exe"; fi
    echo ""
    echo "==> 预计输出产物："
    [ "$need_tar" -eq 1 ] && echo "    $archive_path"
    if [ "$need_appimage" -eq 1 ]; then
        echo "    $appdir/（AppDir）"
        [ "$appdir_only" -eq 0 ] && echo "    $appimage_path"
    fi
    echo ""
    echo "==> --verify-only 结束（未构建、未拷贝、未打包）"
    exit 0
fi

# 3. tar.gz 便携包构建
build_tar() {
    echo ""
    echo "==> [tar] 收集便携包到 $stage_dir"
    rm -rf "$stage_dir"
    mkdir -p "$stage_dir/models" "$stage_dir/data"

    install -m 755 "$exe" "$stage_dir/$exe_name"
    for onnx in "$models_dir"/*.onnx; do
        [ -e "$onnx" ] || continue
        if [ "$(basename "$onnx")" = "birdtrace.onnx" ] && [ "$include_birdtrace" -eq 0 ]; then
            continue
        fi
        cp -p "$onnx" "$stage_dir/models/"
    done
    cp -p "$catalog_db" "$stage_dir/data/bird_catalog.db"
    cp -a "$taxon_dir" "$stage_dir/data/taxon"
    cp -p "$notice" "$stage_dir/NOTICE"
    cp -p "$root/LICENSE" "$stage_dir/LICENSE"
    cp -p "$agpl" "$stage_dir/LICENSE-AGPL-3.0.txt"
    if [ -f "$icon_png" ]; then
        cp -p "$icon_png" "$stage_dir/icon.png"
    fi
    if [ -f "$icon_svg" ]; then
        cp -p "$icon_svg" "$stage_dir/ftpt.svg"
    fi
    if [ -d "$root/local-lib/exiftool/linux" ]; then
        mkdir -p "$stage_dir/exiftool"
        cp -a "$root/local-lib/exiftool/linux" "$stage_dir/exiftool/linux"
    else
        echo "==> 提示：local-lib/exiftool/linux 不存在，包内不带 ExifTool（目标机器需自装或 PHOTO_EXIFTOOL 指定）"
    fi

    check_dynamic_deps "$stage_dir/$exe_name"

    rm -f "$archive_path"
    tar -czf "$archive_path" -C "$dist_dir" ftpt

    local archive_size
    archive_size=$(du -h "$archive_path" | cut -f1)
    echo "==> [tar] 完成：$archive_path（$archive_size）"
    (cd "$stage_dir" && find . -maxdepth 2 | sort | sed 's/^\./ftpt/')
}

# 递归收集非 excludelist 动态库到 $appdir/usr/lib/ 并设置相对 RPATH
collect_appimage_libs() {
    local bin="$1"
    local lib_dst="$2"
    mkdir -p "$lib_dst"

    echo "==> [AppImage] 收集非宿主核心/图形栈动态库到 usr/lib/"
    local queue=("$bin")
    local idx=0
    declare -A seen_libs=()

    while [ "$idx" -lt "${#queue[@]}" ]; do
        local current="${queue[$idx]}"
        idx=$((idx + 1))

        local ldd_lines
        ldd_lines=$(ldd "$current" 2>/dev/null || true)
        if echo "$ldd_lines" | grep -q 'not found' && [ -d "$root/local-lib" ]; then
            ldd_lines=$(LD_LIBRARY_PATH="${LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}$root/local-lib" ldd "$current" 2>/dev/null || true)
        fi

        while IFS= read -r line; do
            [ -n "$line" ] || continue
            # 跳过无 => 的行（linux-vdso / ld-linux 绝对路径等）
            case "$line" in
                *" => "*) ;;
                *) continue ;;
            esac
            local soname rest resolved
            soname=$(echo "$line" | awk '{print $1}')
            rest="${line#* => }"
            resolved=$(echo "$rest" | awk '{print $1}')

            if is_excluded_lib "$soname"; then
                continue
            fi
            if [ "$resolved" = "not" ] || [ ! -f "$resolved" ]; then
                die "无法解析必要动态库：$soname（来源：$current）"
            fi
            if [ -n "${seen_libs[$soname]+x}" ]; then
                continue
            fi
            seen_libs["$soname"]="$resolved"
            cp -L "$resolved" "$lib_dst/$soname"
            chmod 755 "$lib_dst/$soname"
            queue+=("$lib_dst/$soname")
        done <<< "$ldd_lines"
    done

    if command -v patchelf >/dev/null 2>&1; then
        patchelf --set-rpath '$ORIGIN/../lib' "$bin"
        local so
        for so in "$lib_dst"/*.so*; do
            [ -f "$so" ] || continue
            patchelf --set-rpath '$ORIGIN' "$so"
        done
        echo "    patchelf RPATH 已写入（bin: \$ORIGIN/../lib，libs: \$ORIGIN）"
    else
        echo "    提示：未安装 patchelf，运行时由 AppRun 的 LD_LIBRARY_PATH 加载 usr/lib/"
    fi

    # 自检 1：严禁宿主核心/图形栈库混入 usr/lib/
    local bundled_count=0
    local so_file so_base
    for so_file in "$lib_dst"/*.so*; do
        [ -f "$so_file" ] || continue
        so_base=$(basename "$so_file")
        if is_excluded_lib "$so_base"; then
            die "excludelist 违规：$so_base 不应被打包进 usr/lib/"
        fi
        echo "      + usr/lib/$so_base"
        bundled_count=$((bundled_count + 1))
    done
    [ "$bundled_count" -gt 0 ] || echo "      （无额外非基础动态库需打包）"

    # 自检 2：在 AppDir usr/lib 环境下 ldd 必须零 not found
    local verify_ldd
    verify_ldd=$(LD_LIBRARY_PATH="$lib_dst" ldd "$bin" 2>&1 || true)
    if echo "$verify_ldd" | grep -q 'not found'; then
        echo "$verify_ldd" >&2
        die "AppDir 二进制仍存在未解析的动态依赖"
    fi
}

# 4. AppDir 组装 + 自检 + AppImage 封装
build_appimage() {
    echo ""
    echo "==> [AppImage] 组装规范 AppDir：$appdir"
    rm -rf "$appdir"
    mkdir -p \
        "$appdir/usr/bin" \
        "$appdir/usr/lib" \
        "$appdir/usr/share/applications" \
        "$appdir/usr/share/metainfo" \
        "$appdir/usr/share/ftpt/models" \
        "$appdir/usr/share/ftpt/data"

    # 4.1 二进制与只读数据资产（全部留在 AppDir 只读区）
    install -m 755 "$exe" "$appdir/usr/bin/ftpt"
    for onnx in "$models_dir"/*.onnx; do
        [ -e "$onnx" ] || continue
        if [ "$(basename "$onnx")" = "birdtrace.onnx" ] && [ "$include_birdtrace" -eq 0 ]; then
            continue
        fi
        cp -p "$onnx" "$appdir/usr/share/ftpt/models/"
    done
    cp -p "$catalog_db" "$appdir/usr/share/ftpt/data/bird_catalog.db"
    cp -a "$taxon_dir" "$appdir/usr/share/ftpt/data/taxon"

    if [ -d "$root/local-lib/exiftool/linux" ]; then
        mkdir -p "$appdir/usr/share/ftpt/exiftool"
        cp -a "$root/local-lib/exiftool/linux" "$appdir/usr/share/ftpt/exiftool/linux"
        chmod +x "$appdir/usr/share/ftpt/exiftool/linux/exiftool" 2>/dev/null || true
    else
        echo "==> 提示：local-lib/exiftool/linux 不存在，AppImage 不内置 ExifTool（运行时回退系统 exiftool / FlashRaw）"
    fi

    # 4.2 许可与署名文本（根目录与 share/ftpt 各留一份，方便审计与查阅）
    for legal in "$notice" "$root/LICENSE" "$agpl"; do
        cp -p "$legal" "$appdir/"
        cp -p "$legal" "$appdir/usr/share/ftpt/"
    done

    # 4.3 应用图标：多尺寸 hicolor PNG（48/128/256/512）+ scalable SVG + 根 ftpt.png + .DirIcon + usr/bin/icon.png
    local src_icon="$icon_png"
    local generated_tmp_icon=""
    if [ ! -f "$src_icon" ]; then
        if [ -f "$icon_svg" ] && command -v magick >/dev/null 2>&1; then
            echo "==> [AppImage] 未找到仓库根 icon.png，从 assets/ftpt.svg 渲染 512x512 图标"
            generated_tmp_icon=$(mktemp --suffix=.png)
            magick -background none -density 384 "$icon_svg" -resize 512x512 "PNG32:$generated_tmp_icon"
            src_icon="$generated_tmp_icon"
        else
            echo "==> [AppImage] 提示：未检测到仓库根 icon.png，自动生成 256x256 占位图标（放入仓库根 icon.png 即可替换）"
            generated_tmp_icon=$(mktemp --suffix=.png)
            generate_fallback_png "$generated_tmp_icon" 256
            src_icon="$generated_tmp_icon"
        fi
    fi

    local sz
    for sz in 16 24 32 48 64 96 128 192 256 512; do
        resize_png_icon "$src_icon" "$appdir/usr/share/icons/hicolor/${sz}x${sz}/apps/ftpt.png" "$sz"
    done
    if [ -f "$icon_svg" ]; then
        mkdir -p "$appdir/usr/share/icons/hicolor/scalable/apps"
        cp -p "$icon_svg" "$appdir/usr/share/icons/hicolor/scalable/apps/ftpt.svg"
    fi
    # AppDir 根图标与 .DirIcon（256x256 为 AppImage 规范推荐尺寸）+ usr/bin/icon.png（兼容原便携布局）
    cp -p "$appdir/usr/share/icons/hicolor/256x256/apps/ftpt.png" "$appdir/ftpt.png"
    ln -sf ftpt.png "$appdir/.DirIcon"
    cp -p "$appdir/usr/share/icons/hicolor/512x512/apps/ftpt.png" "$appdir/usr/bin/icon.png"
    [ -n "$generated_tmp_icon" ] && rm -f "$generated_tmp_icon"

    # 4.4 规范 .desktop（根级 + usr/share/applications/ 供 appstreamcli validate-tree 校验）
    local desktop_file="$appdir/${appstream_id}.desktop"
    cat > "$desktop_file" <<'EOF'
[Desktop Entry]
Type=Application
Name=Photo Tool
GenericName=Photo Management and Culling
GenericName[zh_CN]=照片管理与筛选
Comment=Browse, cull, recognize species, and convert photos
Comment[zh_CN]=浏览、标记、识别与转换照片
Exec=ftpt %F
Icon=ftpt
Terminal=false
Categories=Graphics;Photography;Viewer;
Keywords=ftpt;photo;bird;raw;cull;exif;viewer;
Keywords[zh_CN]=ftpt;照片;图片;看图;筛片;观鸟;鸟类识别;RAW;
MimeType=image/jpeg;image/png;image/tiff;image/webp;image/x-dcraw;image/x-nikon-nef;image/x-canon-cr2;image/x-sony-arw;image/x-adobe-dng;image/x-fuji-raf;image/x-panasonic-rw2;
StartupWMClass=ftpt
StartupNotify=false
EOF
    cp -p "$desktop_file" "$appdir/usr/share/applications/${appstream_id}.desktop"

    # 4.5 AppStream 元数据（Reverse-DNS 标准 ID，零警告通过 appstreamcli 与 appimagetool）
    local release_date
    release_date=$(date -u +%Y-%m-%d)
    local metainfo_file="$appdir/usr/share/metainfo/${appstream_id}.appdata.xml"
    cat > "$metainfo_file" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<component type="desktop-application">
  <id>${appstream_id}</id>
  <metadata_license>CC0-1.0</metadata_license>
  <project_license>AGPL-3.0-or-later</project_license>
  <name>Photo Tool</name>
  <summary>Desktop photo management, culling, and AI species recognition</summary>
  <developer id="io.github.mtaech">
    <name>Photo Tool Contributors</name>
  </developer>
  <url type="homepage">https://github.com/mtaech/ftpt</url>
  <description>
    <p>
      Photo Tool (ftpt) is a native GPUI desktop application for fast photo browsing,
      culling, RAW previewing, non-destructive adjustments, and offline BioCLIP species recognition.
    </p>
  </description>
  <launchable type="desktop-id">${appstream_id}.desktop</launchable>
  <provides>
    <binary>ftpt</binary>
  </provides>
  <content_rating type="oars-1.1" />
  <releases>
    <release version="${version}" date="${release_date}" />
  </releases>
</component>
EOF

    # 4.6 AppRun（POSIX sh：透传参数，设置 APPDIR / LD_LIBRARY_PATH / PHOTO_DATA_DIR / PHOTO_EXIFTOOL）
    cat > "$appdir/AppRun" <<'EOF'
#!/bin/sh
set -eu

HERE="$(dirname "$(readlink -f "$0")")"
export APPDIR="${APPDIR:-$HERE}"
export LD_LIBRARY_PATH="${APPDIR}/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export PHOTO_DATA_DIR="${PHOTO_DATA_DIR:-$APPDIR/usr/share/ftpt}"
if [ -z "${PHOTO_EXIFTOOL:-}" ] && [ -f "$APPDIR/usr/share/ftpt/exiftool/linux/exiftool" ]; then
    export PHOTO_EXIFTOOL="$APPDIR/usr/share/ftpt/exiftool"
fi

exec "$APPDIR/usr/bin/ftpt" "$@"
EOF
    chmod 755 "$appdir/AppRun"

    # 4.7 收集动态依赖并做 AppDir 全套自检
    collect_appimage_libs "$appdir/usr/bin/ftpt" "$appdir/usr/lib"
    check_dynamic_deps "$appdir/usr/bin/ftpt"

    echo "==> [AppImage] AppDir 自检"
    sh -n "$appdir/AppRun" || die "AppRun 语法校验失败"
    [ -x "$appdir/AppRun" ] || die "AppRun 缺少可执行权限"
    [ -f "$appdir/ftpt.png" ] && [ -L "$appdir/.DirIcon" ] || die "缺少根图标 ftpt.png 或 .DirIcon"
    if command -v desktop-file-validate >/dev/null 2>&1; then
        desktop-file-validate "$desktop_file" || die "desktop-file-validate 校验失败：$desktop_file"
        echo "    desktop-file-validate : PASS"
    fi
    if command -v appstreamcli >/dev/null 2>&1; then
        appstreamcli validate --no-net "$metainfo_file" || die "appstreamcli 校验失败：$metainfo_file"
        echo "    appstreamcli validate : PASS"
    fi

    if [ "$appdir_only" -eq 1 ]; then
        local appdir_size
        appdir_size=$(du -sh "$appdir" | cut -f1)
        echo ""
        echo "==> [AppImage] --appdir-only 完成：$appdir（$appdir_size，可直接执行 $appdir/AppRun）"
        return 0
    fi

    # 4.8 调用 appimagetool 封装 .AppImage
    local appimagetool_bin=""
    if ! appimagetool_bin=$(find_appimagetool); then
        echo "" >&2
        echo "警告：未找到 appimagetool，已生成完整并通过自检的 AppDir：$appdir" >&2
        echo "  安装指引：下载 https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${arch}.AppImage" >&2
        echo "  赋权后放到 ~/.local/bin/appimagetool，或通过 APPIMAGETOOL=/path/to/appimagetool 重试；" >&2
        echo "  也可直接运行 $appdir/AppRun 验证，或加 --appdir-only 仅构建 AppDir。" >&2
        exit 1
    fi

    local tool_args=("--comp" "$comp")
    # zstd 默认等级较高，对 600MB+ 模型/向量包耗时较长；level 3 兼顾速度与体积
    if [ "$comp" = "zstd" ]; then
        tool_args+=("--mksquashfs-opt" "-Xcompression-level" "--mksquashfs-opt" "3")
    fi
    if [ -n "${APPIMAGE_RUNTIME_FILE:-}" ]; then
        [ -f "$APPIMAGE_RUNTIME_FILE" ] || die "APPIMAGE_RUNTIME_FILE 不存在：$APPIMAGE_RUNTIME_FILE"
        tool_args+=("--runtime-file" "$APPIMAGE_RUNTIME_FILE")
    fi

    echo "==> [AppImage] 封装 $appimage_path（comp=$comp, arch=$arch）"
    rm -f "$appimage_path"
    ARCH="$arch" "$appimagetool_bin" "${tool_args[@]}" "$appdir" "$appimage_path" \
        || die "appimagetool 封装失败"
    chmod 755 "$appimage_path"

    local img_size
    img_size=$(du -h "$appimage_path" | cut -f1)
    echo ""
    echo "==> [AppImage] 完成：$appimage_path（$img_size）"
}

[ "$need_tar" -eq 1 ] && build_tar
[ "$need_appimage" -eq 1 ] && build_appimage
