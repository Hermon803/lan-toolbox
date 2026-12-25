#!/usr/bin/env bash
set -euo pipefail

PROJECT_DIR="${1:-/workspace}"
OUT_APK="${2:-/workspace/LanToolbox.apk}"
BUILD_DIR="/tmp/lan_toolbox_build"
ANDROID_JAR="${ANDROID_SDK_ROOT}/platforms/android-34/android.jar"
BUILD_TOOLS="${ANDROID_SDK_ROOT}/build-tools/34.0.0"
KEYSTORE="${PROJECT_DIR}/debug.keystore"

rm -rf "${BUILD_DIR}"
mkdir -p "${BUILD_DIR}/gen" "${BUILD_DIR}/classes" "${BUILD_DIR}/dex" "${BUILD_DIR}/compiled_res"

echo "[1/6] 编译资源 (aapt2 compile)..."
"${BUILD_TOOLS}/aapt2" compile --dir "${PROJECT_DIR}/res" -o "${BUILD_DIR}/compiled_res.zip"

echo "[2/6] 链接资源并生成 R.java (aapt2 link)..."
"${BUILD_TOOLS}/aapt2" link \
  -o "${BUILD_DIR}/unsigned.apk" \
  -I "${ANDROID_JAR}" \
  --manifest "${PROJECT_DIR}/AndroidManifest.xml" \
  --java "${BUILD_DIR}/gen" \
  "${BUILD_DIR}/compiled_res.zip" \
  --auto-add-overlay

echo "[3/6] 编译 Java 源码 (javac)..."
find "${PROJECT_DIR}/src" "${BUILD_DIR}/gen" -name "*.java" > "${BUILD_DIR}/sources.txt"
javac -encoding UTF-8 -source 11 -target 11 \
  -cp "${ANDROID_JAR}" \
  -d "${BUILD_DIR}/classes" \
  @"${BUILD_DIR}/sources.txt"

echo "[4/6] 转换为 DEX (d8)..."
find "${BUILD_DIR}/classes" -name "*.class" > "${BUILD_DIR}/classes.txt"
"${BUILD_TOOLS}/d8" \
  --lib "${ANDROID_JAR}" \
  --min-api 26 \
  --output "${BUILD_DIR}/dex" \
  $(cat "${BUILD_DIR}/classes.txt")

echo "[5/6] 打包 DEX 并对齐 (zipalign)..."
cp "${BUILD_DIR}/unsigned.apk" "${BUILD_DIR}/with_dex.apk"
(cd "${BUILD_DIR}/dex" && jar uf "${BUILD_DIR}/with_dex.apk" classes.dex)
"${BUILD_TOOLS}/zipalign" -f -p 4 "${BUILD_DIR}/with_dex.apk" "${BUILD_DIR}/aligned.apk"

echo "[6/6] 生成签名密钥并签名 APK (apksigner)..."
if [ ! -f "${KEYSTORE}" ]; then
  keytool -genkeypair -v \
    -keystore "${KEYSTORE}" \
    -storepass android \
    -alias androiddebugkey \
    -keypass android \
    -keyalg RSA \
    -keysize 2048 \
    -validity 10000 \
    -dname "CN=LanToolbox,O=Local,C=CN" >/dev/null 2>&1
fi

"${BUILD_TOOLS}/apksigner" sign \
  --ks "${KEYSTORE}" \
  --ks-pass pass:android \
  --ks-key-alias androiddebugkey \
  --key-pass pass:android \
  --out "${OUT_APK}" \
  "${BUILD_DIR}/aligned.apk"

echo "构建完成: ${OUT_APK}"
ls -lh "${OUT_APK}"
