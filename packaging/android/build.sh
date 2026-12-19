#!/bin/sh
# The Android build: target/android/openkumite.apk, for arm64 phones, tablets and TV boxes (and an arm64 emulator),
# signed with the release key when ANDROID_KEYSTORE names it (releases), else the SDK's debug key
# (~/.android/debug.keystore, made if missing). The game is libopenkumite.so in a
# NativeActivity (AndroidManifest.xml; OpenKumiteActivity.java, its one Java class, made into classes.dex with javac
# and d8: no Gradle). Needs the Android SDK (ANDROID_HOME: build-tools, a platform), its NDK (ANDROID_NDK_HOME),
# cargo-ndk (cargo install cargo-ndk) and a JDK (javac, keytool, apksigner).
# usage: sh packaging/android/build.sh
set -e
cd "$(dirname "$0")/../.."
: "${ANDROID_HOME:?the Android SDK}" "${ANDROID_NDK_HOME:?the Android NDK}"
tools=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
platform=$(ls -d "$ANDROID_HOME"/platforms/android-[0-9]* | sort -V | tail -1)/android.jar
target=${CARGO_TARGET_DIR:-target}
rustup target add aarch64-linux-android >/dev/null 2>&1 || true
# (the library alone, as a shared one: the desktop build keeps it an rlib)
cargo ndk -t arm64-v8a -P 26 rustc --lib --release -p openkumite --crate-type cdylib
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/res/mipmap" "$tmp/apk/lib/arm64-v8a" "$target/android"
cp packaging/web/icon-192.png "$tmp/res/mipmap/icon.png"
cp "$target/aarch64-linux-android/release/libopenkumite.so" "$tmp/apk/lib/arm64-v8a/"
# custom Vulkan driver (custom_driver.rs): the generalized shim wgpu-hal
# loads by absolute path on the Mali route; it dlopens the imported ICD named
# in driver.conf (internal storage), falling back to the system driver
"$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android26-clang" -shared -fPIC -O2 \
    -Wl,-soname,libokdrivershim.so -Wl,-rpath,'$ORIGIN' \
    -o "$tmp/apk/lib/arm64-v8a/libokdrivershim.so" packaging/android/ok_driver_shim.c -ldl
# libadrenotools (BSD-2-Clause, packaging/android/ADRENOTOOLS_LICENSE.txt):
# the custom-driver loader for BOTH Turnip (Adreno) and PanVK (Mali) —
# plain dlopen of an ICD is blocked by Android linker namespaces (proven
# 2026-12-19). Pinned bylaws/libadrenotools 8fae8ce, built shared so the
# hook libraries extract beside libopenkumite.so in nativeLibraryDir.
git clone --quiet https://github.com/bylaws/libadrenotools "$tmp/libadrenotools"
git -C "$tmp/libadrenotools" checkout --quiet 8fae8ce
git -C "$tmp/libadrenotools" submodule update --init --recursive --quiet
cmake -S "$tmp/libadrenotools" -B "$tmp/adrenotools-build" -G Ninja \
    -DCMAKE_TOOLCHAIN_FILE="$ANDROID_NDK_HOME/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-28 \
    -DBUILD_SHARED_LIBS=ON -DCMAKE_BUILD_TYPE=Release >/dev/null
cmake --build "$tmp/adrenotools-build" -j"$(nproc)" >/dev/null
for lib in libadrenotools.so libhook_impl.so libmain_hook.so libfile_redirect_hook.so libgsl_alloc_hook.so; do
    found=$(find "$tmp/adrenotools-build" -name "$lib" | head -1)
    [ -n "$found" ] || { echo "missing $lib from libadrenotools build"; exit 1; }
    cp "$found" "$tmp/apk/lib/arm64-v8a/"
done
mkdir -p "$tmp/apk/assets/licenses"
cp packaging/android/ADRENOTOOLS_LICENSE.txt "$tmp/apk/assets/licenses/libadrenotools.txt"
echo "bundled libadrenotools hook libraries"
"$tools/aapt2" compile --dir "$tmp/res" -o "$tmp/res.zip"
"$tools/aapt2" link -o "$tmp/base.apk" --manifest packaging/android/AndroidManifest.xml -I "$platform" -R "$tmp/res.zip"
javac -nowarn --release 17 -classpath "$platform" -d "$tmp/classes" packaging/android/OpenKumiteActivity.java
"$tools/d8" --min-api 26 --lib "$platform" --output "$tmp/apk" $(find "$tmp/classes" -name '*.class')
(cd "$tmp/apk" && zip -q -r ../base.apk lib classes.dex assets)
"$tools/zipalign" -f -p 4 "$tmp/base.apk" "$tmp/aligned.apk"
# the release key (ANDROID_KEYSTORE, its ANDROID_KEYSTORE_PASSWORD and ANDROID_KEY_ALIAS: a release's APK updates an
# installed one only when signed by the same key), else the SDK's debug key (made if missing)
if [ -n "${ANDROID_KEYSTORE:-}" ]; then
    : "${ANDROID_KEYSTORE_PASSWORD:?the password of the release keystore}"
    "$tools/apksigner" sign --ks "$ANDROID_KEYSTORE" --ks-pass env:ANDROID_KEYSTORE_PASSWORD \
        --ks-key-alias "${ANDROID_KEY_ALIAS:-openkumite}" --out "$target/android/openkumite.apk" "$tmp/aligned.apk"
else
    key=$HOME/.android/debug.keystore
    if [ ! -f "$key" ]; then
        mkdir -p "$HOME/.android"
        keytool -genkeypair -keystore "$key" -storepass android -alias androiddebugkey -keypass android -keyalg RSA \
            -validity 10000 -dname "CN=Android Debug,O=Android,C=US"
    fi
    "$tools/apksigner" sign --ks "$key" --ks-pass pass:android --out "$target/android/openkumite.apk" "$tmp/aligned.apk"
fi
echo "built $target/android/openkumite.apk"
