default: check

# The fast gates also run before each commit.
hooks:
    git config core.hooksPath tools/hooks

build:
    cargo build --workspace

# Full Rust gate: format, pedantic clippy, tests, supply-chain policy.
check:
    cargo fmt --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    sh dist/tests/wifi-power-save.sh
    cargo deny check --hide-inclusion-graph

# Android gate: ktlint with the Compose rules, and Android Lint (warnings as errors, existing findings in the baseline).
android-check:
    cd apps/android && ./gradlew ktlintCheck lintDebug

# Windows gate: the crates that already build for Windows, cross-checked here (tools/win-check.sh).
win-check:
    tools/win-check.sh

# Every release package into target/dist (see tools/release.sh): `just release`, or `just release deb rpm`.
release *kinds:
    tools/release.sh {{kinds}}

# Andromeda Link.app for arm64 macOS (cross on Linux) against the desktop checkout around this repo, into
# target/macos; build dirs stay in target/macos/build for the next run.
mac-app desktop="..":
    LIBDESK_ANY_COMMIT=1 MAC_BUILD_DIR=target/macos/build dist/macos/build.sh {{desktop}} target/macos

# A worktree that shares this checkout's target dir, so it does not rebuild every crate from scratch.
worktree name:
    git worktree add ../andromeda-link-{{name}} -b {{name}}
    ln -s {{justfile_directory()}}/target ../andromeda-link-{{name}}/target

# The Link window against the libdesk of the desktop checkout around this repo (any commit), installed into
# target/window/root; build dirs stay in target/window for the next run.
window desktop="..":
    LIBDESK_ANY_COMMIT=1 WINDOW_BUILD_DIR=target/window dist/window/build.sh {{desktop}} target/window/root
