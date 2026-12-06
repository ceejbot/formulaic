BINNAME := "formulaic"
RELATIVE_TAP_PATH := "../../homebrew-tap/"

_help:
    just -l

# Test Rust and the embedded Homebrew download strategy.
test:
    cargo nextest run --locked
    "${RUBY:-ruby}" tests/gh_download_strategy_test.rb

# Run the same checks we run in CI. Requires nightly.
ci: test
    cargo clippy
    cargo +nightly fmt

fmt:
    cargo +nightly fmt

# Ask for clippy's opinion.
lint: fmt
    cargo clippy --fix

# Install required tools
setup:
    brew tap ceejbot/tap
    brew install fzf tomato semver-bump cargo-nextest
    rustup install nightly

# Tag a new version for release.
tag BUMP:
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ -n "$(git status --porcelain)" ]]; then
        echo "Start from a clean working tree so the tag matches the tested source." >&2
        exit 1
    fi
    current=$(tomato get package.version Cargo.toml)
    version=$(semver-bump {{ BUMP }} "$current")
    tomato set package.version "$version" Cargo.toml &> /dev/null
    # Refresh the package's own lock entry without re-resolving dependencies.
    cargo check
    # Fail before tagging if Cargo changed anything else (including checksums).
    diff -u <(git show HEAD:Cargo.lock | awk -v version="$version" '
        prev == "name = \"{{ BINNAME }}\"" && /^version = / { $0 = "version = \"" version "\"" }
        { print; prev = $0 }
    ') Cargo.lock
    just test
    git commit Cargo.toml Cargo.lock -m "v${version}"
    git tag "v${version}"
    echo "Release tagged for version v${version}"

# Release formulaic by hand using the local build of itself.
release:
    #!/usr/bin/env bash
    set -e
    mkdir -p dist
    cd dist
    tag=$(git describe --tags --abbrev=0)
    release_url=$(gh release create "$tag" --generate-notes)
    for target in "aarch64-apple-darwin" "x86_64-apple-darwin"; do
    	cargo +stable build --release --target $target
    	tar czf {{ BINNAME }}-$target.tar.gz --strip-components=2  target/$target/release/{{ BINNAME }}
    	gh release upload "$tag" "{{ BINNAME }}-$target.tar.gz"
    	sha256sum {{ BINNAME }}-$target.tar.gz > {{ BINNAME }}-"$target".tar.gz.sha256
    	gh release upload "$tag" "{{ BINNAME }}-$target.tar.gz.sha256"
    done
    formula_file=$(cargo run -- ../Cargo.toml)
    cd ..
    mv dist/$formula_file {{ RELATIVE_TAP_PATH }}/Formula/
    cd {{ RELATIVE_TAP_PATH }} || exit
    git add Formula/$(basename $formula_file)
    git commit -m "$(basename -s .rb $formula_file) $tag"
