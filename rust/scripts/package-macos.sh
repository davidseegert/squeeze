#!/bin/bash
# Build a distributable macOS app bundle for Squeeze:
#   dist/Squeeze.app   (self-contained: Homebrew dylibs bundled in Contents/Frameworks)
#   dist/Squeeze-<version>-<arch>.dmg
#   dist/Squeeze-<version>-<arch>.zip
#
# Environment:
#   CODESIGN_IDENTITY   "-" (ad-hoc, default) or a Developer ID Application identity
#   NOTARY_PROFILE      optional notarytool keychain profile; when set with a real identity the
#                       app/DMG are submitted to Apple's notary service and stapled
#   BUILD_NUMBER        optional CFBundleVersion (defaults to a UTC timestamp)
#   OUT_DIR             optional output directory (defaults to rust/dist)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
cd "$ROOT"

APP_NAME="Squeeze"
BIN_NAME="squeeze"
PROFILE="release"
SKIP_BUILD=0
MAKE_DMG=1
MAKE_ZIP=1
OUT_DIR="${OUT_DIR:-$ROOT/dist}"
IDENTITY="${CODESIGN_IDENTITY:--}"
NOTARY_PROFILE="${NOTARY_PROFILE:-}"

usage() {
    cat <<'EOF'
Usage: scripts/package-macos.sh [options]

Options:
  --debug              Use the debug binary instead of release
  --skip-build         Reuse the existing target binary
  --no-dmg             Skip the DMG
  --no-zip             Skip the ZIP
  --identity <id>      codesign identity ("-" for ad-hoc; default: $CODESIGN_IDENTITY or "-")
  --output <dir>       Output directory (default: rust/dist)
  -h, --help           Show this help

Environment: CODESIGN_IDENTITY, NOTARY_PROFILE, BUILD_NUMBER, OUT_DIR.
Homebrew pkg-config, libavif and jpeg-xl are required to build.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --debug) PROFILE="debug"; shift ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        --no-dmg) MAKE_DMG=0; shift ;;
        --no-zip) MAKE_ZIP=0; shift ;;
        --identity) IDENTITY="${2:?--identity needs a value}"; shift 2 ;;
        --output) OUT_DIR="${2:?--output needs a value}"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

[ "$(uname -s)" = "Darwin" ] || { echo "This script packages a macOS app and must run on macOS." >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "python3 is required (Xcode Command Line Tools)." >&2; exit 1; }
command -v iconutil >/dev/null 2>&1 || { echo "iconutil is required (Xcode Command Line Tools)." >&2; exit 1; }
command -v codesign >/dev/null 2>&1 || { echo "codesign is required (Xcode Command Line Tools)." >&2; exit 1; }

VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' Cargo.toml)"
[ -n "$VERSION" ] || { echo "Could not read the package version from Cargo.toml." >&2; exit 1; }
ARCH="$(uname -m)"
BUILD_NUMBER="${BUILD_NUMBER:-$(date -u +%Y%m%d%H%M)}"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

# ── Build ────────────────────────────────────────────────────────────────────
if [ "$SKIP_BUILD" -eq 0 ]; then
    if [ "$PROFILE" = "release" ]; then
        echo "▸ Building release binary (cargo build --release --locked)…"
        cargo build --release --locked
    else
        echo "▸ Building debug binary (cargo build --locked)…"
        cargo build --locked
    fi
fi
BIN="$ROOT/target/$PROFILE/$BIN_NAME"
[ -x "$BIN" ] || { echo "Binary not found at $BIN — run without --skip-build first." >&2; exit 1; }

# ── Icon ─────────────────────────────────────────────────────────────────────
ICON="$ROOT/packaging/AppIcon.icns"
if [ ! -f "$ICON" ] || [ "$ROOT/packaging/AppIcon.svg" -nt "$ICON" ]; then
    if command -v rsvg-convert >/dev/null 2>&1; then
        bash "$HERE/make-icon.sh"
    elif [ ! -f "$ICON" ]; then
        echo "packaging/AppIcon.icns is missing and rsvg-convert (brew install librsvg) is not installed." >&2
        exit 1
    fi
fi

# ── App bundle skeleton ──────────────────────────────────────────────────────
APP="$OUT_DIR/$APP_NAME.app"
STAGE_DMG="$OUT_DIR/.dmg-stage"
rm -rf "$APP" "$STAGE_DMG"
CONTENTS="$APP/Contents"
mkdir -p "$CONTENTS/MacOS" "$CONTENTS/Resources" "$CONTENTS/Frameworks"

echo "▸ Assembling $APP_NAME.app (version $VERSION, build $BUILD_NUMBER, $ARCH)…"
cp "$BIN" "$CONTENTS/MacOS/$APP_NAME"
chmod 755 "$CONTENTS/MacOS/$APP_NAME"
cp "$ROOT/packaging/Info.plist" "$CONTENTS/Info.plist"
PLIST_BUDDY="/usr/libexec/PlistBuddy"
"$PLIST_BUDDY" -c "Set :CFBundleShortVersionString $VERSION" "$CONTENTS/Info.plist"
"$PLIST_BUDDY" -c "Set :CFBundleVersion $BUILD_NUMBER" "$CONTENTS/Info.plist"
"$PLIST_BUDDY" -c "Set :CFBundleExecutable $APP_NAME" "$CONTENTS/Info.plist"
plutil -lint "$CONTENTS/Info.plist" >/dev/null
cp "$ICON" "$CONTENTS/Resources/AppIcon.icns"

# ── Bundle non-system dylibs and rewrite install names ───────────────────────
echo "▸ Bundling codec libraries into Contents/Frameworks…"
python3 "$HERE/bundle-dylibs.py" "$CONTENTS/MacOS/$APP_NAME" "$CONTENTS/Frameworks"

# ── Code signing (inside-out; dylibs → main binary → bundle) ────────────────
if [ "$IDENTITY" = "-" ]; then
    SIGN_ARGS=(--force --sign - --timestamp=none)
    echo "▸ Ad-hoc signing (set CODESIGN_IDENTITY to a Developer ID Application for distribution)…"
else
    SIGN_ARGS=(--force --sign "$IDENTITY" --options runtime --timestamp)
    echo "▸ Signing with identity: $IDENTITY (hardened runtime)…"
fi
if [ -n "$NOTARY_PROFILE" ] && [ "$IDENTITY" = "-" ]; then
    echo "  ! NOTARY_PROFILE is set but the app is ad-hoc signed; skipping notarization." >&2
    NOTARY_PROFILE=""
fi
for lib in "$CONTENTS"/Frameworks/*.dylib; do
    [ -e "$lib" ] || continue
    codesign "${SIGN_ARGS[@]}" "$lib" >/dev/null
done
codesign "${SIGN_ARGS[@]}" "$CONTENTS/MacOS/$APP_NAME"
codesign "${SIGN_ARGS[@]}" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

notarize() {
    local path="$1" out
    echo "▸ Submitting $(basename "$path") to Apple's notary service (profile: $NOTARY_PROFILE)…"
    if ! out="$(xcrun notarytool submit "$path" --keychain-profile "$NOTARY_PROFILE" --wait 2>&1)"; then
        printf '%s\n' "$out" >&2
        return 1
    fi
    printf '%s\n' "$out" | tail -n 4
    if ! printf '%s\n' "$out" | grep -q 'status: Accepted'; then
        echo "Notarization failed for $(basename "$path")." >&2
        return 1
    fi
}

# When notarizing, submit the app first (as a zip), then staple it so both the
# DMG and the ZIP contain the stapled app.
if [ -n "$NOTARY_PROFILE" ]; then
    TMP_ZIP="$OUT_DIR/.notarize-$APP_NAME.zip"
    rm -f "$TMP_ZIP"
    ditto -c -k --keepParent "$APP" "$TMP_ZIP"
    notarize "$TMP_ZIP"
    rm -f "$TMP_ZIP"
    xcrun stapler staple "$APP"
    xcrun stapler validate "$APP" >/dev/null
    echo "▸ App notarized and stapled."
fi

# ── ZIP ──────────────────────────────────────────────────────────────────────
ZIP="$OUT_DIR/$APP_NAME-$VERSION-$ARCH.zip"
if [ "$MAKE_ZIP" -eq 1 ]; then
    rm -f "$ZIP"
    ditto -c -k --keepParent "$APP" "$ZIP"
    echo "▸ ZIP written: $ZIP"
fi

# ── DMG ──────────────────────────────────────────────────────────────────────
DMG="$OUT_DIR/$APP_NAME-$VERSION-$ARCH.dmg"
if [ "$MAKE_DMG" -eq 1 ]; then
    mkdir -p "$STAGE_DMG"
    ditto "$APP" "$STAGE_DMG/$APP_NAME.app"
    ln -s /Applications "$STAGE_DMG/Applications"
    rm -f "$DMG"
    echo "▸ Creating disk image…"
    # hdiutil can transiently report "Resource busy" right after a fresh bundle is written
    # (Spotlight/LaunchServices indexing); retry a few times before giving up.
    attempt=1
    until hdiutil create -volname "$APP_NAME $VERSION" -srcfolder "$STAGE_DMG" -ov -format UDZO -fs HFS+ "$DMG" >/dev/null; do
        if [ "$attempt" -ge 4 ]; then
            echo "hdiutil create failed after $attempt attempts." >&2
            exit 1
        fi
        attempt=$((attempt + 1))
        sleep 2
    done
    rm -rf "$STAGE_DMG"

    if [ "$IDENTITY" != "-" ]; then
        codesign --force --sign "$IDENTITY" --timestamp "$DMG" >/dev/null
        codesign --verify "$DMG"
    fi
    if [ -n "$NOTARY_PROFILE" ]; then
        notarize "$DMG"
        xcrun stapler staple "$DMG"
        xcrun stapler validate "$DMG" >/dev/null
        echo "▸ DMG notarized and stapled."
    fi
    echo "▸ DMG written: $DMG"
fi

# ── Summary ──────────────────────────────────────────────────────────────────
echo
echo "Done — $APP_NAME $VERSION ($ARCH)"
printf '  app: %s\n' "$APP"
[ "$MAKE_DMG" -eq 1 ] && printf '  dmg: %s (%s)\n' "$DMG" "$(du -h "$DMG" | awk '{print $1}')"
[ "$MAKE_ZIP" -eq 1 ] && printf '  zip: %s (%s)\n' "$ZIP" "$(du -h "$ZIP" | awk '{print $1}')"
if [ "$MAKE_DMG" -eq 1 ]; then
    shasum -a 256 "$DMG" | awk '{print "  sha256: " $1 "  " $2}'
fi
echo
echo "Launch with: open \"$APP\""
