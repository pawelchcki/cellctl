#!/usr/bin/env bash
# Build cellctl + luci-app-cellctl .ipk packages without an OpenWrt
# buildroot. Output goes under packaging/ipk/out/. See build_ipk()
# below for the actual archive shape (gzipped tar, not ar — the
# opkg shipped with OpenWrt 24.10 rejects ar-format with
# "Malformed package file"; gzipped-tar is the format that works).
#
# Run from repo root:
#   cargo build-cellctl
#   ./packaging/ipk/build.sh

set -euo pipefail

# This script uses GNU-tar-only flags (`--owner` / `--group`) so the
# resulting tarballs have stable uid/gid metadata regardless of the
# host build environment. BSD tar (the default on macOS) accepts
# `--uid` / `--gid` but not these spellings, so check up front and
# fail with a clear hint rather than producing a broken .ipk.
if ! tar --version 2>/dev/null | grep -q '^tar (GNU tar)'; then
    echo "build.sh: GNU tar required (BSD tar lacks --owner/--group)." >&2
    echo "  on macOS:    brew install gnu-tar && export PATH=\"\$(brew --prefix gnu-tar)/libexec/gnubin:\$PATH\"" >&2
    exit 1
fi

cd "$(dirname "${BASH_SOURCE[0]}")/../.."

VERSION="0.1.0-1"
ARCH="aarch64_cortex-a53"            # matches OpenWrt 24.10 mediatek/filogic
OUT="packaging/ipk/out"
WORK="packaging/ipk/work"
BIN="target/aarch64-unknown-linux-none/release/cellctl"

# Compute Installed-Size in kilobytes for a packed `data/` tree.
# Empty-string check guards against `du` failing with stderr-only
# output (e.g. permission errors); without it the control file
# would silently emit `Installed-Size:` with no value.
installed_size_kb() {
    local data_dir="$1"
    local size
    size=$(du -sk "$data_dir" | cut -f1)
    if [[ -z "$size" ]]; then
        echo "installed_size_kb: empty size for $data_dir" >&2
        exit 1
    fi
    echo "$size"
}

# Emit the boilerplate control-file header. Caller appends the
# `Description:` block (which differs per package) afterwards.
write_control_header() {
    local pkg=$1 deps=$2 section=$3 arch=$4 size=$5 dst=$6
    cat > "$dst" <<EOF
Package: $pkg
Version: $VERSION
Depends: $deps
Source: $pkg
Section: $section
SourceName: $pkg
License: Apache-2.0
Architecture: $arch
Installed-Size: $size
EOF
}

# Write stdin to a path and chmod 0755 — used for postinst/prerm
# maintainer scripts.
write_script() {
    local dst=$1
    cat > "$dst"
    chmod 0755 "$dst"
}

if [[ ! -x "$BIN" ]]; then
    echo "missing $BIN — run 'cargo build-cellctl' first" >&2
    exit 1
fi

rm -rf "$WORK" "$OUT"
mkdir -p "$WORK" "$OUT"

# ----------------------------------------------------------------------
# Package 1: cellctl
# ----------------------------------------------------------------------
PKG=cellctl
P_WORK="$WORK/$PKG"
mkdir -p "$P_WORK/control" "$P_WORK/data/usr/sbin" \
         "$P_WORK/data/etc/init.d" "$P_WORK/data/etc/config" \
         "$P_WORK/data/lib/netifd/proto"

cp "$BIN"                                         "$P_WORK/data/usr/sbin/cellctl"
cp packaging/procd/cellctl.init                   "$P_WORK/data/etc/init.d/cellctl"
cp packaging/openwrt/files/etc/config/cellctl     "$P_WORK/data/etc/config/cellctl"
cp packaging/openwrt/files/lib/netifd/proto/cellctl.sh \
   "$P_WORK/data/lib/netifd/proto/cellctl.sh"
chmod 0755 "$P_WORK/data/usr/sbin/cellctl" \
           "$P_WORK/data/etc/init.d/cellctl" \
           "$P_WORK/data/lib/netifd/proto/cellctl.sh"

write_control_header cellctl "libc, netifd" net "$ARCH" \
    "$(installed_size_kb "$P_WORK/data")" "$P_WORK/control/control"
cat >> "$P_WORK/control/control" <<EOF
Description:  Generic cellular-modem control daemon (FM350-class).
 Provides AT-engine, SMS storage, and USSD over an in-tree ubus
 server (registers the cellctl object on /var/run/ubus.sock).
 Ships a netifd proto handler (proto cellctl) that exposes each
 modem as a Linux interface — see /etc/config/cellctl for the
 /etc/config/network glue.
EOF

cat > "$P_WORK/control/conffiles" <<EOF
/etc/config/cellctl
EOF

write_script "$P_WORK/control/postinst" <<'EOF'
#!/bin/sh
[ -n "${IPKG_INSTROOT:-}" ] && exit 0
# enable: failures are real defects (RO fs, missing symlink target).
# Surface to opkg's output; don't suppress.
/etc/init.d/cellctl enable
# restart: best-effort. Service may be intentionally stopped, the
# tty may be absent, etc. Don't fail the install over it.
/etc/init.d/cellctl restart >/dev/null 2>&1 || true
exit 0
EOF

write_script "$P_WORK/control/prerm" <<'EOF'
#!/bin/sh
[ -n "${IPKG_INSTROOT:-}" ] && exit 0
# stop: best-effort. May already be down.
/etc/init.d/cellctl stop >/dev/null 2>&1 || true
# disable: real defect if it fails (RO fs); surface it.
/etc/init.d/cellctl disable
exit 0
EOF

build_ipk() {
    local pkg="$1" workdir="$2" arch="$3"
    # OpenWrt's .ipk is a gzipped tar containing
    #   ./debian-binary       (just "2.0\n")
    #   ./control.tar.gz
    #   ./data.tar.gz
    # The opkg shipped with OpenWrt 24.10 rejects ar-format with
    # "Malformed package file"; the gzipped-tar layout below works.
    ( cd "$workdir/control" && tar --owner=0 --group=0 -czf "../control.tar.gz" . )
    ( cd "$workdir/data"    && tar --owner=0 --group=0 -czf "../data.tar.gz"    . )
    echo "2.0" > "$workdir/debian-binary"
    ( cd "$workdir" && tar --owner=0 --group=0 -czf \
        "../../out/${pkg}_${VERSION}_${arch}.ipk" \
        debian-binary control.tar.gz data.tar.gz )
}
build_ipk "$PKG" "$P_WORK" "$ARCH"

# ----------------------------------------------------------------------
# Package 2: luci-app-cellctl
# ----------------------------------------------------------------------
PKG=luci-app-cellctl
P_WORK="$WORK/$PKG"
mkdir -p "$P_WORK/control" \
         "$P_WORK/data/etc/uci-defaults" \
         "$P_WORK/data/usr/share/luci/menu.d" \
         "$P_WORK/data/usr/share/rpcd/acl.d" \
         "$P_WORK/data/www/luci-static/resources/view/cellctl"

cp packaging/luci/files/etc/uci-defaults/40_luci-app-cellctl \
   "$P_WORK/data/etc/uci-defaults/40_luci-app-cellctl"
cp packaging/luci/files/usr/share/luci/menu.d/luci-app-cellctl.json \
   "$P_WORK/data/usr/share/luci/menu.d/luci-app-cellctl.json"
cp packaging/luci/files/usr/share/rpcd/acl.d/luci-app-cellctl.json \
   "$P_WORK/data/usr/share/rpcd/acl.d/luci-app-cellctl.json"
cp packaging/luci/htdocs/luci-static/resources/view/cellctl/*.js \
   "$P_WORK/data/www/luci-static/resources/view/cellctl/"
chmod 0755 "$P_WORK/data/etc/uci-defaults/40_luci-app-cellctl"

write_control_header luci-app-cellctl "cellctl, rpcd, luci-base" luci all \
    "$(installed_size_kb "$P_WORK/data")" "$P_WORK/control/control"
cat >> "$P_WORK/control/control" <<EOF
Description:  LuCI views + rpcd ACL for cellctl.
 Adds Network → Cellular menu with Overview, SMS, and Modems
 pages. Talks to cellctl directly over the ubus broker.
EOF

write_script "$P_WORK/control/postinst" <<'EOF'
#!/bin/sh
[ -n "${IPKG_INSTROOT:-}" ] && exit 0
/etc/init.d/rpcd reload >/dev/null 2>&1 || true
exit 0
EOF

build_ipk "$PKG" "$P_WORK" all

ls -la "$OUT"/
