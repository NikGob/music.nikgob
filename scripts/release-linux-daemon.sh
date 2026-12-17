#!/usr/bin/env bash
# Builds nikgobd, the headless music.nikgob player/server without a window,
# for Linux (x86_64 or aarch64) and packs it into releases/:
#
#   nikgobd-<version>-linux-<arch>.tar.gz   the binary, example config,
#                                           systemd user & system units,
#                                           Dockerfile/compose, and README
#
# Usage:
#   ./scripts/release-linux-daemon.sh [x86_64|aarch64|all]
#   (defaults to the host architecture)
#
# Uses cargo-zigbuild so the binary links against an older glibc (2.35 on
# x86_64, 2.36 on aarch64) and runs on Debian 12 / Ubuntu 22.04+ / Proxmox /
# Raspberry Pi OS bookworm / Arch / Fedora with zero GUI dependencies.
# cpal always builds its ALSA host, so libasound for the target arch is
# fetched once from Debian bookworm into a cached sysroot (cpal's PulseAudio
# host is pure Rust and needs no system library).
#
# One-time setup:
#   Arch:          sudo pacman -S --needed zig curl libarchive xz llvm
#   Debian/Ubuntu: sudo apt-get install curl libarchive-tools xz-utils llvm
#   cargo install --locked cargo-zigbuild
#   rustup target add x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu
#
# Environment overrides:
#   CARGO_TARGET_DIR       Cargo build directory (default <repo>/target)
#   CARGO_BUILD_JOBS       parallel jobs (default 4)
#   NIKGOB_DAEMON_GLIBC    glibc floor for the target (overrides arch defaults)
#   NIKGOB_X86_64_GLIBC    glibc floor for x86_64 (default 2.35)
#   NIKGOB_ARM64_GLIBC     glibc floor for aarch64 (default 2.36)
#   NIKGOB_DAEMON_SYSROOT  ALSA sysroot directory (single-arch runs)
#   NIKGOB_X86_64_SYSROOT  ALSA sysroot for x86_64
#   NIKGOB_ARM64_SYSROOT   ALSA sysroot for aarch64
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ "$#" -gt 1 ]; then
  echo "usage: $0 [x86_64|aarch64|all]" >&2
  exit 2
fi

req="${1:-$(uname -m)}"
case "$req" in
  x86_64|amd64) arches=(x86_64) ;;
  aarch64|arm64) arches=(aarch64) ;;
  all) arches=(x86_64 aarch64) ;;
  *) echo "unsupported arch '$req' (expected x86_64, aarch64, or all)" >&2; exit 2 ;;
esac

# The version under [workspace.package].
version="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\([^"]*\)".*/\1/p}' "$root/Cargo.toml")"
[ -n "$version" ] || { echo "no workspace version in Cargo.toml" >&2; exit 1; }
target="${CARGO_TARGET_DIR:-$root/target}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
out="$root/releases"
mkdir -p "$out"

for tool in cargo cargo-zigbuild zig curl bsdtar xz sha256sum; do
  command -v "$tool" >/dev/null || { echo "missing $tool (see the setup at the top of $0)" >&2; exit 1; }
done

suite=bookworm

# Keep host paths out of panics and backtraces.
remap="--remap-path-prefix=$root=nikgob"
remap="$remap --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo"
remap="$remap --remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=rustup"

build_arch() {
  local arch="$1"
  local triple pkg_suffix deb_arch deb_multiarch glibc sysroot config_src
  case "$arch" in
    aarch64)
      triple=aarch64-unknown-linux-gnu
      pkg_suffix=aarch64_unknown_linux_gnu
      deb_arch=arm64
      deb_multiarch=aarch64-linux-gnu
      glibc="${NIKGOB_DAEMON_GLIBC:-${NIKGOB_ARM64_GLIBC:-2.36}}"
      sysroot="${NIKGOB_DAEMON_SYSROOT:-${NIKGOB_ARM64_SYSROOT:-${XDG_CACHE_HOME:-$HOME/.cache}/nikgob/aarch64-sysroot}}"
      config_src="$root/packaging/linux/nikgobd.toml"
      ;;
    x86_64)
      triple=x86_64-unknown-linux-gnu
      pkg_suffix=x86_64_unknown_linux_gnu
      deb_arch=amd64
      deb_multiarch=x86_64-linux-gnu
      glibc="${NIKGOB_DAEMON_GLIBC:-${NIKGOB_X86_64_GLIBC:-2.35}}"
      sysroot="${NIKGOB_DAEMON_SYSROOT:-${NIKGOB_X86_64_SYSROOT:-${XDG_CACHE_HOME:-$HOME/.cache}/nikgob/x86_64-sysroot}}"
      config_src="$root/packaging/linux/nikgobd-server.toml"
      ;;
    *)
      echo "internal error: unknown arch $arch" >&2
      exit 1
      ;;
  esac

  if command -v rustup >/dev/null && ! rustup target list --installed | grep -qx "$triple"; then
    echo "missing the Rust target: rustup target add $triple" >&2
    exit 1
  fi

  local multiarch="$sysroot/usr/lib/$deb_multiarch"

  # Fetch libasound2 and libasound2-dev from Debian bookworm once per arch,
  # verified against Debian's Packages index SHA-256.
  if [ ! -f "$multiarch/pkgconfig/alsa.pc" ]; then
    echo "ALSA for $arch: fetching Debian $suite ($deb_arch) packages into $sysroot"
    mkdir -p "$sysroot"
    local work
    work="$(mktemp -d)"
    curl -fsSL "https://deb.debian.org/debian/dists/$suite/main/binary-$deb_arch/Packages.xz" | xz -d > "$work/Packages"
    for pkg in libasound2 libasound2-dev; do
      local file="" sum=""
      read -r file sum < <(awk -v p="$pkg" '
        $1 == "Package:" { hit = ($2 == p); file = ""; sum = "" }
        hit && $1 == "Filename:" { file = $2 }
        hit && $1 == "SHA256:" { sum = $2 }
        hit && file != "" && sum != "" { print file, sum; exit }
      ' "$work/Packages") || true
      [ -n "${file:-}" ] && [ -n "${sum:-}" ] || { echo "no $pkg in Debian $suite ($deb_arch) index" >&2; rm -rf "$work"; exit 1; }
      curl -fsSL "https://deb.debian.org/debian/$file" -o "$work/$pkg.deb"
      echo "$sum  $work/$pkg.deb" | sha256sum -c --quiet - || { echo "$pkg: download checksum mismatch" >&2; rm -rf "$work"; exit 1; }
      bsdtar -xOf "$work/$pkg.deb" 'data.tar.*' | bsdtar -xf - -C "$sysroot"
      echo "  $pkg ($(basename "$file"))"
    done
    rm -rf "$work"
    [ -f "$multiarch/pkgconfig/alsa.pc" ] || { echo "no alsa.pc in $multiarch/pkgconfig after unpacking" >&2; exit 1; }
  fi

  echo "nikgobd $version for $triple (glibc $glibc): building"
  (
    cd "$root"
    export PKG_CONFIG_ALLOW_CROSS=1
    export "PKG_CONFIG_SYSROOT_DIR_${pkg_suffix}=$sysroot"
    export "PKG_CONFIG_LIBDIR_${pkg_suffix}=$multiarch/pkgconfig:$sysroot/usr/share/pkgconfig"
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$remap" \
      nice -n 19 cargo zigbuild --release --locked -p nikgobd --target "$triple.$glibc"
  )

  local bin="$target/$triple/release/nikgobd"
  [ -x "$bin" ] || { echo "no binary at $bin" >&2; exit 1; }

  local stage name
  stage="$(mktemp -d)"
  trap 'rm -rf "$stage"' RETURN

  name="nikgobd-$version-linux-$arch"
  mkdir -p "$stage/$name"
  install -m755 "$bin" "$stage/$name/nikgobd"
  if command -v llvm-strip >/dev/null; then
    llvm-strip --strip-unneeded "$stage/$name/nikgobd"
  elif [ "$arch" = "$(uname -m)" ] && command -v strip >/dev/null; then
    strip --strip-unneeded "$stage/$name/nikgobd"
  else
    echo "  (llvm-strip missing: the binary keeps its symbols)"
  fi

  install -m644 "$root/LICENSE.md" "$stage/$name/"
  install -m644 "$config_src" "$stage/$name/nikgobd.toml"
  install -m644 "$root/packaging/linux/nikgobd.service" "$stage/$name/"
  install -m644 "$root/packaging/linux/nikgobd-system.service" "$stage/$name/"
  install -m644 "$root/packaging/linux/Dockerfile" "$stage/$name/"
  install -m644 "$root/packaging/linux/docker-compose.yml" "$stage/$name/"
  {
    echo "nikgobd $version for Linux ($arch, glibc $glibc or newer)"
    echo "Made by NikGob — https://github.com/NikGob/music.nikgob"
    echo
    cat "$root/packaging/linux/README"
  } > "$stage/$name/README"

  if command -v llvm-readelf >/dev/null; then
    local newest needed
    newest="$(llvm-readelf -V "$stage/$name/nikgobd" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n1)"
    needed="$(llvm-readelf -d "$stage/$name/nikgobd" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' | tr '\n' ' ')"
    echo "  needs $newest; links $needed"
  fi

  tar -C "$stage" --owner=0 --group=0 -czf "$out/$name.tar.gz" "$name"
  echo "  $out/$name.tar.gz ($(du -h "$out/$name.tar.gz" | cut -f1))"
}

for arch in "${arches[@]}"; do
  build_arch "$arch"
done
