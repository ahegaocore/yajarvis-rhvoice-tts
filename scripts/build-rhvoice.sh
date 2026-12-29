#!/usr/bin/env bash
# Собирает rhvoice-tts (rhvoice-helper/main.cpp + ядро RHVoice) статически
# под musl через zig c++.
#
# Использование: scripts/build-rhvoice.sh <target-triple> <out>
#   target-triple: aarch64-unknown-linux-musl | armv7-unknown-linux-musleabihf
#                  (те же, что у Rust-части; zig-цель выводится внутри)
#   out:           путь готового бинарника
#
# Окружение:
#   ZIG          путь к zig (по умолчанию: zig из PATH, иначе ~/workspace/toolchain)
#   RHVOICE_SRC  готовый чекаут RHVoice (по умолчанию клонируется в .cache/rhvoice)
set -euo pipefail

TARGET="${1:?usage: build-rhvoice.sh <target-triple> <out>}"
OUT="${2:?usage: build-rhvoice.sh <target-triple> <out>}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

# Пин RHVoice: тот же коммит, что проверен спайком на Мини 2.
RHVOICE_COMMIT="0bfd231900b47805304923da98904af1c4e984d9"
RHVOICE_REPO="https://github.com/RHVoice/RHVoice.git"

case "$TARGET" in
  aarch64-unknown-linux-musl)     ZIG_TARGET="aarch64-linux-musl";     MCPU="" ;;
  armv7-unknown-linux-musleabihf) ZIG_TARGET="arm-linux-musleabihf";   MCPU="-mcpu=cortex_a7" ;;
  aarch64-linux-android)          ZIG_TARGET="android";                MCPU="" ;;
  *) echo "unknown target: $TARGET" >&2; exit 2 ;;
esac

if [ "$ZIG_TARGET" != android ]; then
ZIG="${ZIG:-$(command -v zig || true)}"
if [ -z "$ZIG" ]; then
  for c in "$HOME"/workspace/toolchain/zig-*/zig; do
    [ -x "$c" ] && ZIG="$c" && break
  done
fi
[ -n "$ZIG" ] && [ -x "$ZIG" ] || { echo "zig not found (set ZIG=...)" >&2; exit 1; }
fi

SRC="${RHVOICE_SRC:-$ROOT/.cache/rhvoice}"
if [ ! -d "$SRC/src/core" ]; then
  rm -rf "$SRC"
  mkdir -p "$SRC"
  git -C "$SRC" init -q
  git -C "$SRC" remote add origin "$RHVOICE_REPO"
  git -C "$SRC" fetch -q --depth 1 origin "$RHVOICE_COMMIT"
  git -C "$SRC" checkout -q FETCH_HEAD
fi
# Нужен только sonic из сабмодулей; остальные (голоса, cldr) не тянем.
if [ ! -f "$SRC/external/libs/sonic/sonic.c" ]; then
  git -C "$SRC" submodule update -q --init --depth 1 external/libs/sonic
fi

BUILD="$(mktemp -d)"
trap 'rm -rf "$BUILD"' EXIT
# Станции на Android: вместо zig компилятор из NDK. Обёртка принимает те же
# аргументы (`c++`/`cc -target ...`), поэтому остальной скрипт не меняется.
if [ "$ZIG_TARGET" = android ]; then
  NDK_BIN="$(echo "${ANDROID_NDK_HOME:?нужен Android NDK r25 или новее}"/toolchains/llvm/prebuilt/*/bin)"
  ZIG="$BUILD/ndk-cc"
  cat > "$ZIG" <<SH
#!/bin/sh
tool=clang
[ "\$1" = c++ ] && tool=clang++
shift 3
exec "$NDK_BIN/aarch64-linux-android23-\$tool" "\$@"
SH
  chmod +x "$ZIG"
fi
# config.h генерируется CMake из config.h.in; пути внутри не используются,
# когда data_path/config_path заданы явно (см. rhvoice-helper/main.cpp).
cat > "$BUILD/config.h" <<'EOF'
#pragma once
const char CONFIG_PATH[] = ".";
const char DATA_PATH[] = ".";
EOF

# emoji_data.cpp и unidata.cpp включаются из emoji.cpp/unicode.cpp напрямую.
SOURCES=()
for f in "$SRC"/src/core/*.cpp; do
  case "$(basename "$f")" in
    emoji_data.cpp|unidata.cpp) ;;
    *) SOURCES+=("$f") ;;
  esac
done
SOURCES+=(
  "$SRC/src/lib/lib.cpp"
  "$SRC"/src/hts_engine/*.c
  "$SRC/external/libs/sonic/sonic.c"
  "$ROOT/rhvoice-helper/main.cpp"
)

mkdir -p "$(dirname "$OUT")" "$BUILD/obj"
INCLUDES=(
  -I"$ROOT/rhvoice-helper/shim"
  -I"$BUILD"
  -I"$SRC/src/include"
  -I"$SRC/src/hts_engine"
  -I"$SRC/external/libs/sonic"
  -I"$SRC/src/third-party/rapidxml"
  -I"$SRC/src/third-party/utf8"
)
# C и C++ компилируем раздельно: -std=gnu++14 нельзя применять к C-файлам
# (std::binary_function в ядре убран из C++17 libc++).
OBJECTS=()
for f in "${SOURCES[@]}"; do OBJECTS+=("$BUILD/obj/$(basename "$f").o"); done
export ZIG ZIG_TARGET MCPU BUILD
INCLUDES_STR="${INCLUDES[*]}"
export INCLUDES_STR
printf '%s\n' "${SOURCES[@]}" | xargs -P"$(nproc 2>/dev/null || echo 2)" -I{} bash -c '
  f="$1"; obj="$BUILD/obj/$(basename "$f").o"
  case "$f" in
    *.cpp) exec "$ZIG" c++ -target "$ZIG_TARGET" $MCPU -O2 -std=gnu++14 \
             -Wno-deprecated-declarations -DENABLE_SONIC=1 -DVERSION="\"0bfd231\"" \
             $INCLUDES_STR -c "$f" -o "$obj" ;;
    *)     exec "$ZIG" cc -target "$ZIG_TARGET" $MCPU -O2 \
             -DENABLE_SONIC=1 -DVERSION="\"0bfd231\"" \
             $INCLUDES_STR -c "$f" -o "$obj" ;;
  esac
' _ {}
# shellcheck disable=SC2086
"$ZIG" c++ -target "$ZIG_TARGET" $MCPU -static -s "${OBJECTS[@]}" -lm -o "$OUT"
chmod +x "$OUT"
echo "built $OUT ($TARGET)"
