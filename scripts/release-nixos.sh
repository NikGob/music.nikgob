#!/usr/bin/env bash
# Builds the flake's package and packs a lightweight NixOS release archive into
# releases/music.nikgob-<version>-nixos-x86_64.tar.gz.
#
# By default, the archive contains ONLY the prebuilt music.nikgob derivation
# output (~25-35 MB) plus its direct runtime store-path references: install.sh
# fetches the standard nixpkgs libraries from cache.nixos.org automatically and
# imports music.nikgob with zero Rust compilation.
#
# Pass --full-closure to bundle the entire transitive nixpkgs closure (~370 MB)
# for completely offline / airgapped NixOS installations.
#
# Needs Nix with the nix-command and flakes features. The flake is built from
# a clean copy of the files it uses, so this works from a Windows checkout
# under WSL and never copies a target directory into the store. flake.lock is
# written back when Nix creates or updates it.
set -euo pipefail

full_closure=0
for arg in "$@"; do
  case "$arg" in
    --full-closure) full_closure=1 ;;
    *) echo "usage: $0 [--full-closure]" >&2; exit 2 ;;
  esac
done

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
version="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\([^"]*\)".*/\1/p}' "$root/Cargo.toml")"
[ -n "$version" ] || { echo "no workspace version in Cargo.toml" >&2; exit 1; }
out="$root/releases"
mkdir -p "$out"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
src="$stage/src"
mkdir -p "$src"
for f in flake.nix flake.lock Cargo.toml Cargo.lock LICENSE.md crates packaging vendor; do
  [ -e "$root/$f" ] && cp -r "$root/$f" "$src/"
done
mkdir -p "$src/assets"
for d in brand fonts icons logos; do
  [ -e "$root/assets/$d" ] && cp -r "$root/assets/$d" "$src/assets/"
done

echo "music.nikgob $version: nix build"
nix --extra-experimental-features "nix-command flakes" build "path:$src#nikgob" --out-link "$stage/result" --print-build-logs
cmp -s "$src/flake.lock" "$root/flake.lock" 2>/dev/null || cp "$src/flake.lock" "$root/flake.lock"
store="$(readlink -f "$stage/result")"

name="music.nikgob-$version-nixos-x86_64"
if [ "$full_closure" = 1 ]; then
  name="$name-full"
fi
pack="$stage/$name"
mkdir -p "$pack"
echo "$store" > "$pack/store-path"

if [ "$full_closure" = 1 ]; then
  echo "music.nikgob $version: exporting full offline closure"
  # shellcheck disable=SC2046
  nix-store --export $(nix-store --query --requisites "$store") > "$pack/closure.nar"
  archive_mode="offline full closure (all nixpkgs dependencies bundled)"
else
  echo "music.nikgob $version: exporting lean package (runtime deps from cache.nixos.org)"
  nix-store --export "$store" > "$pack/package.nar"
  nix-store --query --references "$store" | grep -Fxv "$store" > "$pack/references"
  archive_mode="lean package (nixpkgs runtime deps fetched from cache.nixos.org)"
fi

cat > "$pack/install.sh" <<'EOF'
#!/bin/sh
# Installs prebuilt music.nikgob into the Nix store and adds it to your profile
# without compiling Rust from scratch.
# Importing an unsigned NAR needs root, so only that step uses sudo when needed.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
store="$(cat "$here/store-path")"

import_nar() {
  nar="$1"
  if [ "$(id -u)" = 0 ]; then
    nix-store --import < "$nar" > /dev/null
  else
    sudo nix-store --import < "$nar" > /dev/null
  fi
}

if [ ! -e "$store" ]; then
  if [ -f "$here/closure.nar" ]; then
    echo "Importing offline closure into /nix/store..."
    import_nar "$here/closure.nar"
  elif [ -f "$here/package.nar" ]; then
    if [ -s "$here/references" ]; then
      echo "Fetching standard nixpkgs runtime libraries from cache.nixos.org..."
      xargs nix-store --realise < "$here/references" > /dev/null
    fi
    echo "Importing prebuilt music.nikgob into /nix/store..."
    import_nar "$here/package.nar"
  else
    echo "error: neither package.nar nor closure.nar found in $here" >&2
    exit 1
  fi
fi

if [ "${1:-}" != "--no-profile" ]; then
  nixcmd() { nix --extra-experimental-features "nix-command flakes" "$@"; }
  if [ -e "$HOME/.nix-profile/manifest.json" ]; then
    # A `nix profile` profile: drop the previous version, then add this one.
    if nixcmd profile list 2>/dev/null | grep -q 'music\.nikgob'; then
      nixcmd profile remove music.nikgob
    fi
    if nixcmd profile --help 2>&1 | grep -qw add; then
      nixcmd profile add "$store"
    else
      nixcmd profile install "$store"
    fi
  else
    # A nix-env profile.
    if nix-env --query music.nikgob > /dev/null 2>&1; then
      nix-env --uninstall music.nikgob
    fi
    nix-env --install "$store"
  fi
  echo "music.nikgob is in your profile: run nikgob, or find it in the menu."
fi

cat <<MSG
For the whole system instead (non-flake configuration.nix):
  environment.systemPackages = [ (builtins.storePath "$store") ];
The store path stays until garbage collection unless a profile or the
system refers to it.
MSG
EOF
chmod 755 "$pack/install.sh"

nixpkgs_rev="$(sed -n 's/.*"rev": "\([0-9a-f]*\)".*/\1/p' "$src/flake.lock" | head -1)"
cat > "$pack/README" <<EOF
music.nikgob $version for NixOS (x86_64) — $archive_mode
Built from the flake pinned at nixpkgs $nixpkgs_rev.

Quick install (zero compilation):
  ./install.sh               fetch nixpkgs deps, import music.nikgob, add to profile
  ./install.sh --no-profile  only import into /nix/store (then use storePath below)

Store path:
  $store

Why is this archive ~30 MB instead of ~370 MB?
  Only music.nikgob itself is packed here. Standard nixpkgs libraries
  (GTK3, WebKitGTK, Mesa, glibc, etc.) are already cached on cache.nixos.org
  and are downloaded automatically by install.sh.

Using the flake directly (configuration.nix / flake.nix):
  inputs.music-nikgob.url = "github:NikGob/music.nikgob";

  Important: if you use a binary cache (Cachix) to avoid building Rust from
  scratch, do NOT set \`inputs.music-nikgob.inputs.nixpkgs.follows = "nixpkgs"\`.
  Overriding nixpkgs changes derivation hashes and forces a full local compile.
  If a Cachix cache is configured for this repo, enable it once with:
    cachix use <cache-name>

Headless server daemon (nikgobd):
  The flake also exposes packages.x86_64-linux.nikgobd and
  packages.aarch64-linux.nikgobd (zero GUI dependencies).
EOF

tar -C "$stage" --owner=0 --group=0 -czf "$out/$name.tar.gz" "$name"
echo "  $out/$name.tar.gz ($(du -h "$out/$name.tar.gz" | cut -f1))"
