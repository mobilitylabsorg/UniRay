#!/usr/bin/env bash
# Builds the uniray-gateway container image for MikroTik RouterOS.
#
# Usage: scripts/build-gateway.sh [platform...]       (default: linux/arm/v7)
#   platforms: linux/arm/v7, linux/arm64, linux/amd64
#
# Output: build/uniray-gateway-<arch>.tar and build/uniray-gateway-<arch>-lowmem.tar
# (see below), docker archives that RouterOS imports with
# `/container add file=uniray-gateway-<arch>.tar ...`. linux/amd64 and
# linux/arm64 also give build/uniray-gateway-<arch>-lxc.tar.gz, the root
# filesystem as a template Proxmox VE creates an LXC container from (see
# docker/gateway/README.md). Every platform also gives
# build/uniray-gateway-<arch>-openwrt.tar.gz: the binaries and a procd init
# script for running the gateway on OpenWrt itself (docker/gateway/openwrt).
#
# The image holds the gateway, Xray (UniRay's fork, built by build-xray.sh:
# BBRv3 and RACK in its TUN stack), and for the servers Xray cannot run
# uniray-engine (WireGuard, AmneziaWG; Go, static) and NaiveProxy's naive.
# naive is built against glibc, so the image gets the few glibc libraries it
# needs, taken from Debian's image of the same platform. NAIVE=0 leaves naive
# and glibc out (a smaller image without Naive servers).
#
# GEO picks the variants: 0 (default) builds without the geo databases, 1 only
# with them, both builds each artifact twice. A "-geo" variant carries
# geosite.dat and geoip.dat (the Xray release's, as the desktop app bundles:
# see fetch-xray.sh) in /usr/share/xray, for the page's "Services" tab. Xray
# parses them at start and holds what it needs in memory: for a router with
# 64 MB or less take the variant without. The name says which one it is:
# uniray-gateway-<arch>-geo[-lowmem|-lxc|-openwrt].
#
# Needs docker (with buildx), Go 1.25+ (the engine), cargo-zigbuild
# (`cargo install cargo-zigbuild`), Zig (`pip install ziglang` or a system
# package), readelf (binutils) and the Rust targets
# (`rustup target add armv7-unknown-linux-musleabihf aarch64-unknown-linux-musl`).
# Zig cross-compiles the C in the dependencies (ring) without a container.
set -euo pipefail

# Where naive's glibc libraries come from.
GLIBC_IMAGE="debian:bookworm-slim"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# naive and the glibc libraries it needs (and nothing more) into the rootfs.
add_naive() {
  local platform=$1 target=$2 arch=$3 libdir=$4 interp=$5 rootfs=$6
  local naive="$root/build/cache/naive-$arch"
  # fetch-naive.sh checks the archive against its pinned digest.
  [[ -f "$naive" ]] || "$root/scripts/fetch-naive.sh" "$target" "$naive"
  install -m 755 "$naive" "$rootfs/usr/bin/naive"

  local want=(libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 libgcc_s.so.1 "$(basename "$interp")")
  local needed
  needed="$(LC_ALL=C readelf -d "$naive" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p')"
  for lib in $needed; do
    if [[ " ${want[*]} " != *" $lib "* ]]; then
      echo "build-gateway: naive needs $lib, which the image does not get; add it to add_naive" >&2
      exit 1
    fi
  done
  if [[ "$(LC_ALL=C readelf -l "$naive" | sed -n 's/.*interpreter: \(.*\)\]/\1/p')" != "$interp" ]]; then
    echo "build-gateway: naive's program interpreter is not $interp" >&2
    exit 1
  fi

  local container
  # Pulled for this platform first: Docker's classic image store (GitHub's
  # runners) keeps one platform per tag, and the previous platform's image
  # would stand in for it.
  docker pull -q --platform "$platform" "$GLIBC_IMAGE" >/dev/null
  container="$(docker create --platform "$platform" "$GLIBC_IMAGE")"
  mkdir -p "$rootfs/lib" "$rootfs$(dirname "$interp")"
  for lib in "${want[@]}"; do
    docker cp -q -L "$container:/usr/lib/$libdir/$lib" "$rootfs/lib/$lib"
  done
  [[ "$interp" == "/lib/"* ]] || mv "$rootfs/lib/$(basename "$interp")" "$rootfs$interp"
  docker rm "$container" >/dev/null
}

# The default image's root filesystem as an LXC template: an init for LXC to
# start (/sbin/init, the gateway) and the mount points it expects. No
# /etc/resolv.conf: the gateway uses the default gateway as its nameserver
# when the container has none.
make_lxc() {
  local rootfs=$1 out=$2
  local stage="$rootfs-lxc"
  rm -rf "$stage"
  cp -a "$rootfs" "$stage"
  mkdir -p "$stage/dev" "$stage/proc" "$stage/sys" "$stage/sbin"
  ln -s /usr/bin/uniray-gateway "$stage/sbin/init"
  tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$out" .
  rm -rf "$stage"
  echo "build-gateway: $out ($(ls -lh "$out" | awk '{print $5}'))"
}

# The binaries and the procd init script for OpenWrt (docker/gateway/openwrt),
# with the geo databases when the rootfs has them (usr/share/xray):
# no naive and glibc (OpenWrt is musl; Naive servers need a container), no CA
# bundle (the ca-bundle package has it). Unpacked at / it puts the files under
# /opt/uniray; the init script and the settings file are installed from there.
make_openwrt() {
  local rootfs=$1 out=$2 hot=${3:-1}
  local stage="$rootfs-openwrt"
  rm -rf "$stage"
  mkdir -p "$stage/opt/uniray/usr/bin"
  for bin in uniray-gateway xray uniray-engine; do
    install -m 755 "$rootfs/usr/bin/$bin" "$stage/opt/uniray/usr/bin/$bin"
  done
  if [[ -d "$rootfs/usr/share/xray" ]]; then
    mkdir -p "$stage/opt/uniray/usr/share"
    cp -a "$rootfs/usr/share/xray" "$stage/opt/uniray/usr/share/xray"
  fi
  install -m 755 "$root/docker/gateway/openwrt/files/uniray-gateway.init" "$stage/opt/uniray/uniray-gateway.init"
  install -m 600 "$root/docker/gateway/openwrt/files/uniray-gateway.config" "$stage/opt/uniray/uniray-gateway.config"
  # Small routers: rules are applied by restarting Xray, not through its API,
  # whose helper process takes ~30 MB for a moment.
  if [[ "$hot" == 0 ]]; then
    sed -i "s/^\t#option hot_rules '1'$/\toption hot_rules '0'/" "$stage/opt/uniray/uniray-gateway.config"
    grep -q "^.option hot_rules '0'" "$stage/opt/uniray/uniray-gateway.config"
  fi
  tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$out" .
  rm -rf "$stage"
  echo "build-gateway: $out ($(ls -lh "$out" | awk '{print $5}'))"
}

case "${GEO:-0}" in
  0) geos=(0) ;;
  1) geos=(1) ;;
  both) geos=(0 1) ;;
  *) echo "build-gateway: GEO is 0, 1 or both" >&2; exit 1 ;;
esac
geo_dir="$root/build/cache/geo"
if [[ " ${geos[*]} " == *" 1 "* ]]; then
  GEO_ONLY_DIR="$geo_dir" "$root/scripts/fetch-xray.sh"
fi

platforms=("$@")
[[ ${#platforms[@]} -eq 0 ]] && platforms=(linux/arm/v7)

for platform in "${platforms[@]}"; do
  case "$platform" in
    linux/arm/v7) arch=armv7; target=armv7-unknown-linux-musleabihf
                  libdir=arm-linux-gnueabihf; interp=/lib/ld-linux-armhf.so.3 ;;
    linux/arm64)  arch=arm64; target=aarch64-unknown-linux-musl
                  libdir=aarch64-linux-gnu; interp=/lib/ld-linux-aarch64.so.1 ;;
    linux/amd64)  arch=amd64; target=x86_64-unknown-linux-musl
                  libdir=x86_64-linux-gnu; interp=/lib64/ld-linux-x86-64.so.2 ;;
    *) echo "build-gateway: unsupported platform $platform" >&2; exit 1 ;;
  esac
  echo "build-gateway: $platform"

  cargo zigbuild --release -p uniray-gateway --target "$target"

  rootfs="$root/build/gateway-rootfs/$arch"
  rm -rf "$rootfs"
  mkdir -p "$rootfs/usr/bin" "$rootfs/etc/ssl/certs" "$rootfs/data" "$rootfs/tmp"
  chmod 1777 "$rootfs/tmp"
  install -m 755 "$root/target/$target/release/uniray-gateway" "$rootfs/usr/bin/uniray-gateway"
  # Only the core; the geo databases are added per variant (GEO, above).
  "$root/scripts/build-xray.sh" "$target" "$rootfs/usr/bin/xray"
  # Xray verifies TLS (DoH, servers with security "tls") against these roots;
  # it has none built in.
  install -m 644 /etc/ssl/certs/ca-certificates.crt "$rootfs/etc/ssl/certs/ca-certificates.crt"

  if [[ "${NAIVE:-1}" != 0 ]]; then
    add_naive "$platform" "$target" "$arch" "$libdir" "$interp" "$rootfs"
  fi

  # Two images, the same but for the engine: amneziawg-go as it is, and
  # -lowmem, with bounded packet buffers (ENGINE_LOWMEM, see
  # build-engine.sh), which stays within a small memory limit under load.
  for variant in default lowmem; do
    if [[ "$variant" == lowmem ]]; then
      ENGINE_LOWMEM=1 "$root/scripts/build-engine.sh" "$target" "$rootfs/usr/bin/uniray-engine"
      suffix=-lowmem tag=lowmem hot=0
    else
      ENGINE_LOWMEM="" "$root/scripts/build-engine.sh" "$target" "$rootfs/usr/bin/uniray-engine"
      suffix="" tag=latest hot=1
    fi
    for geo in "${geos[@]}"; do
      rm -rf "$rootfs/usr/share/xray"
      name="$arch" gtag="$tag"
      if [[ "$geo" == 1 ]]; then
        mkdir -p "$rootfs/usr/share/xray"
        install -m 644 "$geo_dir/geoip.dat" "$geo_dir/geosite.dat" "$rootfs/usr/share/xray/"
        name="$arch-geo" gtag="$tag-geo"
      fi
      out="$root/build/uniray-gateway-$name$suffix.tar"
      docker buildx build \
        --platform "$platform" \
        --build-context rootfs="$rootfs" \
        --build-arg HOT_RULES="$hot" \
        -f "$root/docker/gateway/Dockerfile" \
        -t "uniray-gateway:$gtag" \
        -o "type=docker,dest=$out" \
        "$root/docker/gateway"
      # The file's size: du shows the blocks it takes, which a compressing
      # filesystem (ZFS, as on the CI runner) makes far smaller.
      echo "build-gateway: $out ($(ls -lh "$out" | awk '{print $5}'))"
      if [[ "$variant" == default && ( "$arch" == amd64 || "$arch" == arm64 ) ]]; then
        make_lxc "$rootfs" "$root/build/uniray-gateway-$name-lxc.tar.gz"
      fi
      # armv7 routers are the small ones: their archive takes the lowmem engine.
      if [[ ( "$variant" == default && "$arch" != armv7 ) || ( "$variant" == lowmem && "$arch" == armv7 ) ]]; then
        make_openwrt "$rootfs" "$root/build/uniray-gateway-$name-openwrt.tar.gz" "$hot"
      fi
    done
  done
  rm -rf "$rootfs/usr/share/xray"
done
