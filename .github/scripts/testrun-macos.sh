#!/bin/bash
# Run in packages/testrun after setup-rust-macos on a disposable NoMac VM.
set -euo pipefail
xcodebuild -version
xcrun --sdk macosx --show-sdk-version
arch=arm64
if [[ "$RELEASE_TARGET" == x86_64-apple-darwin ]]; then
  if ! /usr/bin/arch -x86_64 /usr/bin/true; then
    sudo -n /usr/sbin/softwareupdate --install-rosetta --agree-to-license
  fi
  # Keep the builders' host/target admission: run the pinned Intel
  # compiler and xtask under Rosetta rather than weakening the guard.
  toolchain="$(rustup show active-toolchain | awk '{print $1}')"
  toolchain="${toolchain%-aarch64-apple-darwin}-x86_64-apple-darwin"
  rustup toolchain install "$toolchain" --force-non-host --profile minimal --component llvm-tools
  printf 'RUSTUP_TOOLCHAIN=%s\n' "$toolchain" >> "$GITHUB_ENV"
  # Bindgen's Intel build process needs an Intel libclang, while the
  # runner's Xcode contains only ARM64. Extract the checksum-pinned
  # Intel wheel without installing Python packages or Intel Homebrew.
  mkdir -p "$RUNNER_TEMP/intel-libclang"
  curl --proto '=https' --tlsv1.2 --retry 5 --retry-all-errors -fsSL https://files.pythonhosted.org/packages/e2/e5/fc61bbded91a8830ccce94c5294ecd6e88e496cc85f6704bf350c0634b70/libclang-18.1.1-py2.py3-none-macosx_10_9_x86_64.whl -o "$RUNNER_TEMP/intel-libclang/libclang-18.1.1-py2.py3-none-macosx_10_9_x86_64.whl"
  printf '6f14c3f194704e5d09769108f03185fce7acaf1d1ae4bbb2f30a72c2400cb7c5  %s/intel-libclang/libclang-18.1.1-py2.py3-none-macosx_10_9_x86_64.whl\n' "$RUNNER_TEMP" | shasum -a 256 --check
  unzip -q "$RUNNER_TEMP/intel-libclang/libclang-18.1.1-py2.py3-none-macosx_10_9_x86_64.whl" -d "$RUNNER_TEMP/intel-libclang/unpacked"
  libclang="$(find "$RUNNER_TEMP/intel-libclang/unpacked" -name libclang.dylib -print -quit)"
  [[ -n "$libclang" ]]
  arch=x86_64
  export RUSTUP_TOOLCHAIN="$toolchain"
  /usr/bin/arch -x86_64 /usr/bin/true
else
  libclang="$(dirname "$(xcrun --find clang)")/../lib/libclang.dylib"
fi
test -f "$libclang"
lipo -verify_arch "$arch" "$libclang"
# Test dlopen from a process of the build-script architecture.
printf '%s\n' '#include <dlfcn.h>' '#include <stdio.h>' \
  'int main(int argc, char **argv) { if (dlopen(argv[1], RTLD_NOW)) return 0; puts(dlerror()); return 1; }' |
  xcrun clang -arch "$arch" -x c - -o "$RUNNER_TEMP/check-clang"
"$RUNNER_TEMP/check-clang" "$libclang"
printf 'LIBCLANG_PATH=%s\n' "$(dirname "$libclang")" >> "$GITHUB_ENV"
rustc -vV | grep -Fx "host: $RELEASE_TARGET"
# Exercise the SDK's CoreMedia binding under the same Cargo environment
# as release-build, before fetching Android tools or compiling the product.
cargo test --locked -p xtask --test core_media
if ! java_home="$(/usr/libexec/java_home -F -v 17 2>/dev/null)"; then
  brew install openjdk@17
  java_home="$(brew --prefix openjdk@17)/libexec/openjdk.jdk/Contents/Home"
fi
"$java_home/bin/javac" -version | grep '^javac 17\.'
printf 'JAVA_HOME=%s\n' "$java_home" >> "$GITHUB_ENV"
printf '%s/bin\n' "$java_home" >> "$GITHUB_PATH"
