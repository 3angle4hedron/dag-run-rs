#!/bin/sh
# Install dag-run-rs: build (or fetch) the Rust `dag-run` binary into
# ~/.local/bin, install the engineering/dag-run skill and the Lobotomy plugin.
# Safe to run again; never touches secrets.
#
# PREFIX overrides ~/.local; LOBOTOMY_HOME overrides ~/.lobotomy;
# DAG_RUN_SKILLS_DIR overrides ~/.agents/skills/engineering.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=${PREFIX:-$HOME/.local}
lobotomy_home=${LOBOTOMY_HOME:-$HOME/.lobotomy}
skills_dir=${DAG_RUN_SKILLS_DIR:-$HOME/.agents/skills/engineering}
bin_dir="$prefix/bin"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/Cargo.toml" | head -n 1)
mkdir -p "$bin_dir"

prebuilt() {
  [ "$(uname -s)-$(uname -m)" = Linux-x86_64 ] || {
    echo "no prebuilt binary for $(uname -sm): install Rust (rustup.rs) and run again" >&2
    exit 1
  }
  command -v curl >/dev/null || { echo "missing: curl (or install Rust to build instead)" >&2; exit 1; }
  url="https://github.com/Lobotomy-Labs/dag-run-rs/releases/download/v$version"
  dir=$(mktemp -d)
  trap 'rm -rf "$dir"' EXIT
  curl -fsSL -o "$dir/dag-run-x86_64-linux" "$url/dag-run-v$version-x86_64-linux"
  curl -fsSL -o "$dir/SHA256SUMS.txt" "$url/SHA256SUMS.txt"
  (cd "$dir" && grep ' dag-run-v.*-x86_64-linux$' SHA256SUMS.txt | sha256sum -c -) >/dev/null || {
    echo "checksum mismatch: not installing" >&2
    exit 1
  }
  chmod 755 "$dir/dag-run-x86_64-linux"
  install -m 755 "$dir/dag-run-x86_64-linux" "$bin_dir/dag-run"
}

if command -v cargo >/dev/null 2>&1 && [ -f "$here/Cargo.toml" ]; then
  echo "building dag-run from $here"
  (cd "$here" && cargo build --release --locked --bin dag-run)
  install -m 755 "$here/target/release/dag-run" "$bin_dir/dag-run"
else
  echo "no cargo: fetching release v$version"
  prebuilt
fi
chmod 755 "$bin_dir/dag-run"

if [ -f "$here/skills/dag-run/SKILL.md" ]; then
  mkdir -p "$skills_dir/dag-run"
  cp "$here/skills/dag-run/SKILL.md" "$skills_dir/dag-run/SKILL.md"
fi

if [ -d "$here/plugin" ] && [ -f "$here/plugin/plugin.yaml" ]; then
  mkdir -p "$lobotomy_home/plugins/dag-run"
  cp "$here/plugin/plugin.yaml" "$lobotomy_home/plugins/dag-run/plugin.yaml"
  cp "$here/plugin/__init__.py" "$lobotomy_home/plugins/dag-run/__init__.py"
  if [ -d "$here/plugin/dashboard" ]; then
    mkdir -p "$lobotomy_home/plugins/dag-run/dashboard/dist"
    cp "$here/plugin/dashboard/manifest.json" "$lobotomy_home/plugins/dag-run/dashboard/manifest.json"
    cp "$here/plugin/dashboard/plugin_api.py" "$lobotomy_home/plugins/dag-run/dashboard/plugin_api.py"
    cp "$here/plugin/dashboard/dist/index.js" "$lobotomy_home/plugins/dag-run/dashboard/dist/index.js"
  fi
fi

"$bin_dir/dag-run" --version
echo "installed: $bin_dir/dag-run"
echo "skill:     $skills_dir/dag-run/SKILL.md"
echo "plugin:    $lobotomy_home/plugins/dag-run (enable with: lobotomy plugins enable dag-run)"
