#!/bin/bash
set -e

# Build nobodywho for all Apple platforms and create a single combined
# xcframework (macOS, iOS device, iOS simulator) in the plugin's macOS
# Frameworks/ directory, which is where the podspec vendors it from.
#
# Options:
#   --release             build release instead of debug (default: debug)
#   --skip-build          reuse existing cargo artifacts, don't rebuild
#   --with-x86_64-macos   also build the Intel macOS slice (needs an ONNX Runtime build)
#   --with-x86_64-ios     also build the Intel iOS simulator slice
#   --output-dir DIR      output location (default: darwin/Frameworks)
#
# Heavily vibe-coded.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FLUTTER_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
NOBODYWHO_DIR="$(cd "$FLUTTER_DIR/.." && pwd)"
TARGET_DIR="$NOBODYWHO_DIR/target"
WORK_DIR="$TARGET_DIR/xcframework/work"
OUTPUT_DIR="$FLUTTER_DIR/nobodywho/darwin/Frameworks"

PROFILE=debug
SKIP_BUILD=false
WITH_X86_64_MACOS=false
WITH_X86_64_IOS=false

while [[ $# -gt 0 ]]; do
    case $1 in
        --release)           PROFILE=release; shift ;;
        --skip-build)        SKIP_BUILD=true; shift ;;
        --with-x86_64-macos) WITH_X86_64_MACOS=true; shift ;;
        --with-x86_64-ios)   WITH_X86_64_IOS=true; shift ;;
        --output-dir)        OUTPUT_DIR="$2"; shift 2 ;;
        *) echo "Unknown option: $1" >&2; exit 1 ;;
    esac
done

CARGO_PROFILE_FLAG=""
[ "$PROFILE" = release ] && CARGO_PROFILE_FLAG="--release"

# The x86_64 slices are opt-in: x86_64 macOS needs an ONNX Runtime build, and
# CI only ships an arm64 iOS simulator slice.
MACOS_TARGETS=(aarch64-apple-darwin)
IOS_SIM_TARGETS=(aarch64-apple-ios-sim)
[ "$WITH_X86_64_MACOS" = true ] && MACOS_TARGETS+=(x86_64-apple-darwin)
[ "$WITH_X86_64_IOS" = true ] && IOS_SIM_TARGETS+=(x86_64-apple-ios)
TARGETS=("${MACOS_TARGETS[@]}" "${IOS_SIM_TARGETS[@]}" aarch64-apple-ios)

dylib() { echo "$TARGET_DIR/$1/$PROFILE/libnobodywho_flutter.dylib"; }

# Combine the dylibs for the given targets, or copy if there is only one.
combine_dylibs() {
    local output="$1"; shift
    local -a paths=()
    for target in "$@"; do
        paths+=("$(dylib "$target")")
    done
    if [ ${#paths[@]} -eq 1 ]; then
        cp "${paths[0]}" "$output"
    else
        lipo -create "${paths[@]}" -output "$output"
    fi
}

create_info_plist() {
    cat > "$1" << 'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>nobodywho_flutter</string>
    <key>CFBundleIdentifier</key>
    <string>ooo.nobodywho.flutter</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>nobodywho_flutter</string>
    <key>CFBundlePackageType</key>
    <string>FMWK</string>
    <key>CFBundleVersion</key>
    <string>1</string>
</dict>
</plist>
EOF
}

if ! command -v xcodebuild &> /dev/null; then
    echo "Error: xcodebuild not found. Please install Xcode." >&2
    exit 1
fi

if [ "$SKIP_BUILD" = false ]; then
    if ! command -v rustup &> /dev/null; then
        echo "Error: rustup not found. Please install Rust: https://rustup.rs" >&2
        exit 1
    fi
    rustup target add "${TARGETS[@]}" 2>/dev/null || true

    # Ensure C/C++ dependencies (like llama-cpp-sys) target the correct minimum
    # iOS version instead of the macOS one, which causes linker errors.
    export IPHONEOS_DEPLOYMENT_TARGET=18.5

    for target in "${TARGETS[@]}"; do
        echo "Building $target..."
        cargo build -p nobodywho-flutter --target "$target" $CARGO_PROFILE_FLAG --manifest-path "$NOBODYWHO_DIR/Cargo.toml"
    done
fi

INSTALL_NAME="@rpath/nobodywho_flutter.framework/nobodywho_flutter"
XCFRAMEWORK_OUTPUT="$OUTPUT_DIR/nobodywho_flutter.xcframework"

echo "Creating XCFramework..."
rm -rf "$WORK_DIR" "$XCFRAMEWORK_OUTPUT"
mkdir -p "$WORK_DIR"

# iOS simulator
IOS_SIM_FRAMEWORK="$WORK_DIR/ios-sim/nobodywho_flutter.framework"
mkdir -p "$IOS_SIM_FRAMEWORK"
combine_dylibs "$IOS_SIM_FRAMEWORK/nobodywho_flutter" "${IOS_SIM_TARGETS[@]}"
install_name_tool -id "$INSTALL_NAME" "$IOS_SIM_FRAMEWORK/nobodywho_flutter"
create_info_plist "$IOS_SIM_FRAMEWORK/Info.plist"

# iOS device
IOS_DEVICE_FRAMEWORK="$WORK_DIR/ios-device/nobodywho_flutter.framework"
mkdir -p "$IOS_DEVICE_FRAMEWORK"
combine_dylibs "$IOS_DEVICE_FRAMEWORK/nobodywho_flutter" aarch64-apple-ios
install_name_tool -id "$INSTALL_NAME" "$IOS_DEVICE_FRAMEWORK/nobodywho_flutter"
create_info_plist "$IOS_DEVICE_FRAMEWORK/Info.plist"

# macOS (versioned framework structure, required for deep bundles)
MACOS_FRAMEWORK="$WORK_DIR/macos/nobodywho_flutter.framework"
mkdir -p "$MACOS_FRAMEWORK/Versions/A/Resources"
combine_dylibs "$MACOS_FRAMEWORK/Versions/A/nobodywho_flutter" "${MACOS_TARGETS[@]}"
install_name_tool -id "$INSTALL_NAME" "$MACOS_FRAMEWORK/Versions/A/nobodywho_flutter"
create_info_plist "$MACOS_FRAMEWORK/Versions/A/Resources/Info.plist"
ln -sf A "$MACOS_FRAMEWORK/Versions/Current"
ln -sf Versions/Current/nobodywho_flutter "$MACOS_FRAMEWORK/nobodywho_flutter"
ln -sf Versions/Current/Resources "$MACOS_FRAMEWORK/Resources"

mkdir -p "$OUTPUT_DIR"
xcodebuild -create-xcframework \
    -framework "$MACOS_FRAMEWORK" \
    -framework "$IOS_SIM_FRAMEWORK" \
    -framework "$IOS_DEVICE_FRAMEWORK" \
    -output "$XCFRAMEWORK_OUTPUT"

echo "XCFramework created at: $XCFRAMEWORK_OUTPUT"
