#!/bin/sh
# music.nikgob installer for Linux (x86_64, aarch64) and the Raspberry Pi.
#
#   sh -c 'd=$(mktemp -d) && trap "rm -rf -- \"\$d\"" EXIT \
#     && curl -fsSL https://music.nikgob.com/install.sh -o "$d/install.sh" \
#     && sh "$d/install.sh" "$@"' sh [options] [<ticket>]
#
# Installs for the current user only and never asks for root:
#
#   --daemon (default)  nikgobd, the headless player:
#                         ~/.local/bin/nikgobd
#                         ~/.config/nikgob/nikgobd.toml (an existing one is kept)
#                         ~/.config/systemd/user/nikgobd.service
#   --desktop           the desktop player (x86_64):
#                         ~/.local/bin/nikgob
#                         ~/.local/share/applications/music.nikgob.desktop
#                         ~/.local/share/icons/hicolor/256x256/apps/music.nikgob.png
#
# Every build comes from the GitHub release and is checked against the
# SHA256SUMS.txt published with it. POSIX sh: dash, busybox ash and bash.
set -eu

repo='https://github.com/NikGob/music.nikgob'
latest_api='https://api.github.com/repos/NikGob/music.nikgob/releases/latest'

say() { printf '%s\n' "$*"; }
warn() { printf 'nikgob: %s\n' "$*" >&2; }
die() { warn "$*"; exit 1; }

usage() {
  cat <<'EOF'
Usage: sh install.sh [--daemon | --desktop] [--version <version>] [--no-start] [<ticket>]

Installs music.nikgob from its GitHub releases into your home folder (no root).

  --daemon            nikgobd, the headless player for a Raspberry Pi or any
                      Linux box with speakers (default; x86_64 or aarch64)
  --desktop           the desktop player with its menu entry (x86_64)
  --version <ver>     a release such as 0.2.5 (default: the latest release)
  --no-start          install (and pair) without enabling or starting the
                      nikgobd user service
  -h, --help          show this help
  <ticket>            an invite (nkm1...) from Settings > Mesh > Add device on
                      your PC: nikgobd joins your devices right away
EOF
}

mode=daemon
version=''
start=1
ticket=''
while [ "$#" -gt 0 ]; do
  case "$1" in
    --daemon) mode=daemon ;;
    --desktop) mode=desktop ;;
    --version)
      [ "$#" -ge 2 ] || die "--version needs a value (for example --version 0.2.5)"
      version="$2"
      shift
      ;;
    --version=*) version="${1#--version=}" ;;
    --no-start) start=0 ;;
    -h|--help) usage; exit 0 ;;
    --) shift; break ;;
    -*) usage >&2; die "unknown option: $1" ;;
    *)
      [ -z "$ticket" ] || die "only one ticket can be given"
      ticket="$1"
      ;;
  esac
  shift
done
if [ "$#" -gt 0 ]; then
  [ -z "$ticket" ] && [ "$#" -eq 1 ] || die "only one ticket can be given"
  ticket="$1"
fi

version="${version#v}"
case "$version" in
  *[!0-9A-Za-z.+-]*) die "not a version: $version" ;;
esac

[ -n "${HOME:-}" ] || die "HOME is not set"
[ "$(uname -s)" = Linux ] || die "this installer is for Linux; for Windows download from $repo/releases/latest"
if [ "$(id -u)" = 0 ]; then
  warn "running as root: everything goes into $HOME and the user service needs root's own session."
  warn "run it as the user who plays the music instead (root is not needed)."
fi

machine="$(uname -m)"
case "$machine" in
  aarch64|arm64|armv8*) arch=aarch64 ;;
  x86_64|amd64) arch=x86_64 ;;
  armv6*|armv7*) die "32-bit ARM ($machine) is not supported: install the 64-bit Raspberry Pi OS" ;;
  *) die "no build for $machine (x86_64 and aarch64 only)" ;;
esac
if [ "$arch" = aarch64 ] && [ "$(getconf LONG_BIT 2>/dev/null || echo 64)" = 32 ]; then
  die "the system runs a 64-bit kernel with 32-bit programs: install the 64-bit Raspberry Pi OS"
fi
for loader in /lib/ld-musl-*; do
  if [ -e "$loader" ] && [ ! -e /lib64/ld-linux-x86-64.so.2 ] && [ ! -e /lib/ld-linux-aarch64.so.1 ]; then
    warn "this system uses musl (Alpine): the builds need glibc, install gcompat first (apk add gcompat)"
  fi
  break
done

if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -q -O "$2" "$1"; }
else
  die "curl or wget is needed to download the release"
fi

# The tag of the latest release: where /releases/latest redirects to (or,
# without curl, what the GitHub API names).
latest_tag() {
  if command -v curl >/dev/null 2>&1; then
    url="$(curl -fsSLI --proto '=https' --proto-redir '=https' -o /dev/null -w '%{url_effective}' "$repo/releases/latest")" || return 1
    printf '%s\n' "${url##*/}"
  else
    wget -q -O - "$latest_api" | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1
  fi
}

# The SHA-256 of a file, in lowercase hex.
sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print tolower($1) }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{ print tolower($1) }'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | awk '{ print tolower($NF) }'
  fi
}

if [ -z "$version" ]; then
  tag="$(latest_tag)" || tag=''
  case "$tag" in
    v[0-9]*) ;;
    *) die "could not find the latest release on $repo/releases (try --version <ver>)" ;;
  esac
  version="${tag#v}"
  case "$version" in
    *[!0-9A-Za-z.+-]*) die "unexpected release tag: $tag" ;;
  esac
else
  tag="v$version"
fi
base="$repo/releases/download/$tag"

tmp="$(mktemp -d "${TMPDIR:-/tmp}/nikgob-install.XXXXXX")"
restore_service=0
cleanup() {
  if [ "${restore_service:-0}" = 1 ] && command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload 2>/dev/null || true
    systemctl --user start nikgobd >/dev/null 2>&1 || warn "could not restart previous nikgobd service: systemctl --user status nikgobd"
  fi
  rm -rf "$tmp"
}
trap 'rm -rf "$tmp"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fetch "$base/SHA256SUMS.txt" "$tmp/SHA256SUMS.txt" || die "release $tag publishes no SHA256SUMS.txt or it could not be downloaded from $base: refusing to install it"
[ -s "$tmp/SHA256SUMS.txt" ] || die "SHA256SUMS.txt for $tag is empty: refusing to install it"
sums="$tmp/SHA256SUMS.txt"

# Downloads release asset $1 into $tmp and checks it against SHA256SUMS.txt.
get() {
  asset="$1"
  [ -s "$sums" ] || die "SHA256SUMS.txt is missing: refusing to install $asset"
  want="$(awk -v f="$asset" '$2 == f || $2 == "*" f { print tolower($1); exit }' "$sums")"
  case "$want" in
    *[!0-9a-f]*|'') die "$asset is not listed with a valid SHA-256 in SHA256SUMS.txt of $tag: refusing to install it" ;;
  esac
  [ "${#want}" -eq 64 ] || die "$asset has a malformed SHA-256 in SHA256SUMS.txt of $tag: refusing to install it"
  say "Downloading $asset ($tag)"
  fetch "$base/$asset" "$tmp/$asset" || die "$asset did not download from $base"
  [ -s "$tmp/$asset" ] || die "$asset downloaded empty from $base"
  have="$(sha256_of "$tmp/$asset")"
  [ -n "$have" ] || die "no sha256sum, shasum or openssl to check $asset with"
  [ "$have" = "$want" ] || die "$asset does not match SHA256SUMS.txt of $tag (expected $want, got $have): refusing to install it"
  say "SHA-256 verified"
}

# Installs file $1 as $2 with mode $3, through a rename so a running copy
# is never written over.
put() {
  install -m "$3" "$1" "$2.new"
  mv -f "$2.new" "$2"
}

# Warns about the shared libraries the installed program $1 cannot find.
check_libs() {
  command -v ldd >/dev/null 2>&1 || return 0
  missing="$(ldd "$1" 2>/dev/null | awk '/not found/ { printf "%s ", $1 }')" || missing=''
  [ -z "$missing" ] || warn "missing libraries: ${missing}(see the README of the release for the packages)"
}

path_hint() {
  case ":${PATH:-}:" in
    *":$1:"*) ;;
    *) say "$1 is not on your PATH yet: add it in ~/.profile (export PATH=\"\$HOME/.local/bin:\$PATH\")" ;;
  esac
}

bin="$HOME/.local/bin"
conf="${XDG_CONFIG_HOME:-$HOME/.config}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"

install_daemon() {
  name="nikgobd-$version-linux-$arch"
  get "$name.tar.gz"
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  [ -f "$tmp/$name/nikgobd" ] || die "$name.tar.gz has no $name/nikgobd"
  mkdir -p "$bin" "$conf/nikgob" "$conf/systemd/user"
  has_systemctl=''
  was_active=0
  if command -v systemctl >/dev/null 2>&1; then
    has_systemctl=1
    if systemctl --user is-active --quiet nikgobd 2>/dev/null; then
      was_active=1
      systemctl --user stop nikgobd 2>/dev/null || true
      restore_service=1
      trap 'cleanup' EXIT
    fi
  fi
  put "$tmp/$name/nikgobd" "$bin/nikgobd" 755
  if [ ! -f "$conf/nikgob/nikgobd.toml" ]; then
    sed -e 's/^api_address/#api_address/' -e 's/^name =/#name =/' -e 's/^kind =/#kind =/' -e 's/^output_device/#output_device/' \
      "$tmp/$name/nikgobd.toml" > "$conf/nikgob/nikgobd.toml"
  fi
  install -m 644 "$tmp/$name/nikgobd.service" "$conf/systemd/user/nikgobd.service"
  check_libs "$bin/nikgobd"

  reloaded=''
  if [ -n "$has_systemctl" ] && systemctl --user daemon-reload 2>/dev/null; then
    reloaded=1
  fi

  if [ -n "$ticket" ]; then
    if ! "$bin/nikgobd" pair "$ticket"; then
      if [ "$was_active" = 1 ] && [ -n "$has_systemctl" ]; then
        restore_service=0
        systemctl --user start nikgobd >/dev/null 2>&1 || warn "could not restart previous nikgobd service: systemctl --user status nikgobd"
      fi
      die "pairing failed: make a new invite on the PC and run $bin/nikgobd pair <ticket>"
    fi
  fi

  if [ "$start" = 0 ]; then
    restore_service=0
    say "Not started (--no-start): systemctl --user enable --now nikgobd"
  elif [ -n "$reloaded" ]; then
    restore_service=0
    systemctl --user enable --now nikgobd >/dev/null || die "the service did not start: systemctl --user status nikgobd"
  else
    restore_service=0
    warn "no systemd user session here: run $bin/nikgobd yourself (the unit is in $conf/systemd/user)"
  fi

  if [ -n "$ticket" ]; then
    say "nikgobd $version installed and paired"
  else
    say "nikgobd $version installed"
    say "to pair it: $bin/nikgobd pair <ticket> (Settings > Mesh > Add device on your PC)"
  fi
  if command -v loginctl >/dev/null 2>&1 \
    && [ "$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null || true)" != yes ]; then
    say "to keep it running without a login session: sudo loginctl enable-linger $(id -un)"
  fi
}

install_desktop() {
  [ "$arch" = x86_64 ] || die "the desktop player is built for x86_64 only: on $arch install the headless player (--daemon)"
  if [ -n "$ticket" ]; then
    warn "the desktop player joins your devices from its own window (Settings > Mesh): the ticket is not used"
  fi
  name="music.nikgob-$version-linux-x86_64"
  get "$name.tar.gz"
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  [ -f "$tmp/$name/nikgob" ] || die "$name.tar.gz has no $name/nikgob"
  apps="$data/applications"
  icons="$data/icons/hicolor"
  mkdir -p "$bin" "$apps" "$icons/256x256/apps"
  put "$tmp/$name/nikgob" "$bin/nikgob" 755
  install -m 644 "$tmp/$name/music.nikgob.png" "$icons/256x256/apps/music.nikgob.png"
  # The menu entry starts the program by its full path when that path
  # needs no quoting (~/.local/bin is not on every desktop session's PATH).
  case "$bin" in
    *[!A-Za-z0-9._/-]*) install -m 644 "$tmp/$name/music.nikgob.desktop" "$apps/music.nikgob.desktop" ;;
    *)
      sed "s|^Exec=nikgob\$|Exec=$bin/nikgob|" "$tmp/$name/music.nikgob.desktop" > "$apps/music.nikgob.desktop"
      chmod 644 "$apps/music.nikgob.desktop"
      ;;
  esac
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$apps" >/dev/null 2>&1 || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t "$icons" >/dev/null 2>&1 || true
  fi
  check_libs "$bin/nikgob"
  say "music.nikgob $version installed: open it from the application menu or run $bin/nikgob"
  path_hint "$bin"
}

case "$mode" in
  daemon) install_daemon ;;
  desktop) install_desktop ;;
esac
