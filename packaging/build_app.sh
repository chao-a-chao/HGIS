#!/usr/bin/env bash
# 打包 HGIS.app / zip / DMG（T0007 v0）
# 环境变量：
#   VERSION            覆盖版本号（默认取 Cargo.toml 的 workspace version）
#   BUILD              覆盖 build 号（默认时间戳）
#   CONFIG             debug / release（默认 release）
#   CODESIGN_IDENTITY  签名身份；默认 "-"（ad-hoc）；设为 none 跳过签名
#   NOTARY_PROFILE     notarytool keychain profile；设置后执行公证与 staple
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

APP_NAME="HGIS"
VERSION="${VERSION:-$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)}"
BUILD="${BUILD:-$(date +%Y%m%d%H%M)}"
CONFIG="${CONFIG:-release}"
IDENTITY="${CODESIGN_IDENTITY:--}"
OUT_DIR="$ROOT/build"
APP="$OUT_DIR/$APP_NAME.app"

echo "==> build $APP_NAME $VERSION ($CONFIG, build $BUILD)"
export PATH="$HOME/.cargo/bin:$PATH"
if [ "$CONFIG" = "release" ]; then
  cargo xtask gen-bindings --release
else
  cargo xtask gen-bindings
fi
export HGIS_FFI_PROFILE="$CONFIG"
swift build --disable-sandbox -c "$CONFIG" --package-path apps/HGIS
BIN_DIR="$(swift build --disable-sandbox -c "$CONFIG" --package-path apps/HGIS --show-bin-path)"
BIN="$BIN_DIR/$APP_NAME"
if [ ! -x "$BIN" ]; then
  echo "error: 找不到可执行文件 $BIN" >&2
  exit 1
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$APP_NAME"
printf 'APPL????' > "$APP/Contents/PkgInfo"

# T0011：暂存 PROJ 数据（proj.db）到应用包，运行时由 ProjPaths::bundled_data_dir 发现
if [ "$CONFIG" = "release" ]; then
  cargo build -p hgis-geom --features proj --release
else
  cargo build -p hgis-geom --features proj
fi
./packaging/stage_proj.sh "$APP/Contents/Resources/proj" "$CONFIG"

sed -e "s/@VERSION@/$VERSION/g" -e "s/@BUILD@/$BUILD/g" packaging/Info.plist > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist" >/dev/null

if [ "$IDENTITY" = "none" ]; then
  echo "==> codesign: 跳过"
elif [ "$IDENTITY" = "-" ]; then
  echo "==> codesign: ad-hoc"
  codesign --force --deep --sign - "$APP"
else
  echo "==> codesign: $IDENTITY (hardened runtime)"
  codesign --force --deep --options runtime --timestamp --sign "$IDENTITY" "$APP"
fi

if [ "$IDENTITY" != "none" ]; then
  codesign --verify --deep --strict "$APP"
fi

if [ -n "${NOTARY_PROFILE:-}" ]; then
  echo "==> notarize: $NOTARY_PROFILE"
  ZIP_FOR_NOTARY="$OUT_DIR/$APP_NAME-$VERSION-notary.zip"
  ditto -c -k --keepParent "$APP" "$ZIP_FOR_NOTARY"
  xcrun notarytool submit "$ZIP_FOR_NOTARY" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$APP"
  rm -f "$ZIP_FOR_NOTARY"
else
  echo "==> notarize: 跳过（设置 NOTARY_PROFILE 启用）"
fi

DMG="$OUT_DIR/${APP_NAME}-${VERSION}-Mac-Computer.dmg"
ZIP="$OUT_DIR/${APP_NAME}-${VERSION}-Mac-Computer.zip"
rm -f "$DMG" "$ZIP"
echo "==> dmg + zip"
hdiutil create -volname "$APP_NAME $VERSION" -srcfolder "$APP" -ov -format UDZO "$DMG" >/dev/null
ditto -c -k --keepParent "$APP" "$ZIP"

echo "==> done"
echo "  app: $APP"
echo "  dmg: $DMG"
echo "  zip: $ZIP"
