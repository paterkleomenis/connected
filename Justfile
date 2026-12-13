# Justfile - Task runner for Connected
# Install with: cargo install just
# Usage: just <recipe>

# Cross-platform shell configuration
set shell := ["bash", "-cu"]
set windows-shell := ["cmd.exe", "/c"]

set dotenv-load := true

# Default recipe shows available commands
[private]
default:
    @just --list --unsorted

# Quick start for new contributors
[doc("Setup development environment")]
setup:
    @echo "🦀 Setting up Connected development environment..."
    ./scripts/setup-dev.sh

# Format all code
[doc("Format all code (Rust, TOML, Markdown)")]
fmt:
    cargo fmt
    taplo fmt
    @echo "✅ Formatting complete"

# Run all linters (fast)
[doc("Run all linters (fast - no build)")]
lint:
    cargo fmt -- --check
    cargo clippy -- -D warnings
    typos
    taplo fmt --check
    @echo "✅ All checks passed"

# Type-check only (faster than build)
[doc("Type-check all packages")]
check:
    cargo check

# Build debug version
[doc("Build debug version")]
build:
    cargo build

# Build release version
[doc("Build release version")]
build-release:
    cargo build --release

# Run tests
[doc("Run all tests")]
test:
    cargo test

# Run tests with coverage (requires cargo-tarpaulin)
[doc("Run tests with coverage report")]
test-coverage:
    cargo tarpaulin --workspace --out Html --out Stdout

# Security audit
[doc("Audit dependencies for security vulnerabilities")]
audit:
    cargo audit
    cargo deny check
    @echo "✅ Security audit passed"

# Pre-commit check
[doc("Pre-commit checks")]
pre-commit:
    {{ if os_family() == "windows" { "python -m pre_commit run --all-files --show-diff-on-failure" } else { "python3 -m pre_commit run --all-files --show-diff-on-failure" } }}
    @echo "✅ Pre-commit checks passed"

# Full CI simulation (matches GitHub Actions CI)
[doc("Full CI simulation (slow)")]
ci:
    @echo "=== Pre-commit Hooks & Code Quality ==="
    just pre-commit
    @echo ""
    @echo "=== Security Audit ==="
    just audit
    @echo ""
    @echo "=== Build ==="
    just build
    @echo ""
    @echo "=== Version Checks ==="
    just check-versions
    @echo ""
    @echo "✅ All CI checks passed"

[doc("Check version consistency scripts")]
check-versions:
    {{ if os_family() == "windows" { "if exist scripts\\check-versions.sh (where bash >nul 2>nul && bash scripts/check-versions.sh || echo ⚠️ bash not found, skipping check-versions) else (echo ⚠️ scripts/check-versions.sh not found)" } else { "if [ -f scripts/check-versions.sh ]; then bash scripts/check-versions.sh; else echo \"⚠️ scripts/check-versions.sh not found\"; fi" } }}

# Windows-local CI helpers (PowerShell)
[doc("Run Windows CI steps locally (PowerShell)")]
ci-windows:
    powershell -NoProfile -ExecutionPolicy Bypass -File scripts/ci-windows.ps1

[doc("Build Windows MSIX locally (PowerShell)")]
build-windows-msix ARCH="x64" PROFILE="release":
    cargo build -p connected-desktop-gpui --{{PROFILE}} --target {{ARCH}}-pc-windows-msvc
    just clean-webview-locales PROFILE={{PROFILE}}
    powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-msix.ps1 -Arch {{ARCH}} -Profile {{PROFILE}}

# Clean build artifacts
[doc("Clean build artifacts")]
clean:
    cargo clean
    {{ if os_family() == "windows" { "if exist target rd /s /q target" } else { "rm -rf target" } }}
    @echo ✅ Clean complete

# Update dependencies
[doc("Update all dependencies")]
update:
    cargo update
    cargo upgrade --workspace

# Check for outdated dependencies
[doc("Check for outdated dependencies")]
outdated:
    cargo outdated --workspace

# Build Android library
[doc("Build Android library (requires cargo-ndk)")]
build-android:
    cargo ndk -t aarch64-linux-android -t armv7-linux-androideabi -t x86_64-linux-android -t i686-linux-android -o android/app/build/rustJniLibs/release build --release

# iOS-specific commands
[doc("Generate Swift UniFFI bindings for iOS")]
ios-generate-bindings:
    ./scripts/ios/generate-bindings.sh

[doc("Build Rust iOS libraries and create xcframework")]
ios-build-rust:
    ./scripts/ios/build-rust-ios.sh

[doc("Generate iOS Xcode project from xcodegen spec")]
ios-generate-project:
    xcodegen generate --spec ios/project.yml

# Build macOS App and DMG
[doc("Build macOS .app bundle and DMG installer")]
build-macos:
    {{ if os_family() == "windows" { "echo ERROR: This command is only available on macOS/Linux && exit /b 2" } else { "packaging/macos/build-macos.sh" } }}

# Build Flatpak package
[doc("Build Flatpak package")]
build-flatpak:
    {{ if os_family() == "windows" { "echo ERROR: Flatpak builds are only supported on Linux && exit /b 2" } else { "flatpak run org.flatpak.Builder --force-clean build-dir packaging/flatpak/connected-desktop-bundle.yml" } }}

# Build AppImage package
[doc("Build AppImage package (Linux only)")]
build-appimage:
    {{ if os_family() == "windows" { "echo ERROR: AppImage builds are only supported on Linux && exit /b 2" } else { "packaging/linux/build-appimage.sh --release" } }}

# Build RPM package (Fedora/RHEL)
[doc("Build RPM package (Fedora/RHEL only)")]
build-rpm:
    {{ if os_family() == "windows" { "echo ERROR: RPM builds are only supported on Linux && exit /b 2" } else { "packaging/linux/build-rpm.sh --release" } }}

# Install pre-commit hooks
[doc("Install pre-commit hooks")]
install-hooks:
    python -m pre_commit install
    python -m pre_commit install --hook-type commit-msg
    @echo "✅ Hooks installed"

# Run pre-commit on all files
[doc("Run hooks on all files")]
run-hooks:
    python -m pre_commit run --all-files

# Watch for changes and run checks
[doc("Watch for changes and run checks")]
watch:
    cargo watch -x check -x test

# Generate documentation
[doc("Generate and open documentation")]
docs:
    cargo doc --workspace --no-deps --open

# Benchmark (if benchmarks exist)
[doc("Run benchmarks")]
bench:
    cargo bench --workspace

# Desktop-specific commands
[doc("Run desktop application (debug)")]
run-desktop:
    cargo run -p connected-desktop-gpui

[doc("Run desktop application (release)")]
run-desktop-release:
    cargo run -p connected-desktop-gpui --release

[doc("Run the GPUI desktop application (alias of run-desktop)")]
run-desktop-gpui:
    cargo run -p connected-desktop-gpui

[doc("Run the legacy Dioxus desktop (fallback)")]
run-desktop-dioxus:
    cargo run -p connected-desktop

[doc("Type-check the GPUI desktop application")]
check-gpui:
    cargo check -p connected-desktop-gpui

[doc("Build the GPUI desktop application")]
build-gpui:
    cargo build -p connected-desktop-gpui

[doc("Build the legacy Dioxus desktop (fallback)")]
build-dioxus:
    cargo build -p connected-desktop

[doc("Test the GPUI desktop application")]
test-gpui:
    cargo test -p connected-desktop-gpui

# TUI-specific commands (moved out of the workspace; crate lives elsewhere now)
# All recipes below are commented out until the TUI crate is reinstated.
#[doc("Run TUI application (debug)")]
#run-tui:
#    cargo run -p connected-tui
#
#[doc("Run TUI application (release)")]
#run-tui-release:
#    cargo run -p connected-tui --release
#
#[doc("Run TUI in daemon mode")]
#run-tui-daemon:
#    cargo run -p connected-tui -- --daemon --auto-accept
#
#[doc("Build TUI binary")]
#build-tui:
#    cargo build -p connected-tui
#
#[doc("Build TUI binary (release)")]
#build-tui-release:
#    cargo build -p connected-tui --release
#
#[doc("Print connected-tui --version")]
#tui-version:
#    cargo run -p connected-tui --quiet -- --version
#
#[doc("Generate shell completions for connected-tui")]
#completions-tui:
#    #!/usr/bin/env bash
#    set -euo pipefail
#    OUT_DIR="${COMPLETIONS_OUT_DIR:-target/completions}"
#    mkdir -p "$OUT_DIR"
#    cargo run -p connected-tui --quiet -- \
#        completions bash > "$OUT_DIR/connected-tui.bash"
#    cargo run -p connected-tui --quiet -- \
#        completions zsh  > "$OUT_DIR/connected-tui.zsh"
#    cargo run -p connected-tui --quiet -- \
#        completions fish > "$OUT_DIR/connected-tui.fish"
#    echo "Wrote completions to $OUT_DIR"
#
#[doc("Install connected-tui to /usr/local/bin (Linux)")]
#install-tui: build-tui-release
#    #!/usr/bin/env bash
#    set -euo pipefail
#    BIN="target/release/connected-tui"
#    DEST="${PREFIX:-/usr/local/bin}/connected-tui"
#    echo "Installing $BIN -> $DEST"
#    install -m 0755 "$BIN" "$DEST"
#
#[doc("Install connected-tui systemd unit (requires root)")]
#install-tui-systemd: build-tui-release
#    sudo ./packaging/systemd/install.sh
#
#[doc("Build connected-tui Docker image")]
#docker-build-tui:
#    docker build -f packaging/docker/Dockerfile -t connected-tui:dev .
#
#[doc("Run connected-tui in Docker (foreground)")]
#docker-run-tui: docker-build-tui
#    docker run --rm -it --network=host \
#        -v "{{justfile_directory()}}/tui/config.example.toml:/etc/connected-tui.toml:ro" \
#        -v connected-inbox:/var/lib/connected/inbox \
#        connected-tui:dev
#
#[doc("Bring up connected-tui via docker compose")]
#docker-compose-up-tui:
#    docker compose -f packaging/docker/docker-compose.yml up -d
#
#[doc("Tear down connected-tui via docker compose")]
#docker-compose-down-tui:
#    docker compose -f packaging/docker/docker-compose.yml down

# Android-specific commands
[doc("Build Android debug APK (sideload flavor)")]
build-android-apk:
    {{ if os_family() == "windows" { "cd /d android && gradlew.bat assembleSideloadDebug" } else { "cd android && ./gradlew assembleSideloadDebug" } }}

[doc("Build Android release APK (sideload flavor)")]
build-android-release:
    {{ if os_family() == "windows" { "cd /d android && gradlew.bat assembleSideloadRelease" } else { "cd android && ./gradlew assembleSideloadRelease" } }}

[doc("Install Android debug APK to connected device (sideload flavor)")]
install-android:
    {{ if os_family() == "windows" { "cd /d android && gradlew.bat installSideloadDebug" } else { "cd android && ./gradlew installSideloadDebug" } }}

[doc("Generate only the Android App Bundle (AAB, playStore flavor)")]
build-android-bundle:
    {{ if os_family() == "windows" { "cd /d android && gradlew.bat bundlePlayStoreRelease" } else { "cd android && ./gradlew bundlePlayStoreRelease" } }}

[doc("Lint check Android release build (sideload flavor)")]
lint-android:
    {{ if os_family() == "windows" { "cd /d android && gradlew.bat lintSideloadRelease" } else { "cd android && ./gradlew lintSideloadRelease" } }}

# Android Play Store release
[doc("Build Android release for Play Store (APK + AAB)")]
build-android-playstore:
    {{ if os_family() == "windows" { "cd /d android && powershell -NoProfile -ExecutionPolicy Bypass -File build_release.ps1" } else { "cd android && bash ./build_release.sh" } }}

# Release preparation
[doc("Prepare a release: bump all version files, refresh Cargo.lock, verify")]
prepare-release VERSION:
    echo "Preparing release {{VERSION}}..."
    bash scripts/bump-version.sh {{VERSION}}
    cargo check --quiet
    bash scripts/check-versions.sh
    @echo "✅ Review the changes, then commit and tag {{VERSION}}"

# Docker-based development (if needed later)
[doc("Run commands in Docker (for consistent environment)")]
docker-shell:
    {{ if os_family() == "windows" { "docker run --rm -it -v %CD%:/workspace -w /workspace rust:latest cmd /c echo Docker shell ready" } else { "docker run --rm -it -v $(pwd):/workspace -w /workspace rust:latest bash" } }}

[doc("Cleans up WebView2 localized folders to prevent Microsoft Store ghost languages")]
clean-webview-locales PROFILE="release":
    @echo "Removing WebView2 ghost languages..."
    {{ if os_family() == "windows" { \
        "powershell -NoProfile -Command \"Get-ChildItem -Path target\\" + PROFILE + "\\ -Directory | Where-Object { $_.Name -match '^[a-z]{2}(-[A-Za-z]+)?$' } | Remove-Item -Recurse -Force\"" \
    } else { \
        "for dir in target/" + PROFILE + "/*/; do if [ -f \"$${dir}WebView2Loader.dll.mui\" ] || [ -f \"$${dir}Microsoft.Web.WebView2.Core.dll.mui\" ]; then echo \"Deleting $${dir}...\"; rm -rf \"$${dir}\"; fi; done" \
    } }}
