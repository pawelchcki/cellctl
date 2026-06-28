# LuCI package recipe for cellctl. Sibling to packaging/openwrt/.
#
# The package is data-only: JS view files, an rpcd ACL, the LuCI
# menu entry, and a uci-defaults snippet that reloads rpcd on first
# install. It depends on the cellctl daemon package (which exposes
# the `cellctl` UBUS object) and on rpcd + luci-base + ucode.

include $(TOPDIR)/rules.mk

PKG_NAME:=luci-app-cellctl
PKG_VERSION:=0.1.0
PKG_RELEASE:=1
PKG_LICENSE:=Apache-2.0
PKG_MAINTAINER:=cellctl maintainers

LUCI_TITLE:=LuCI for cellctl (cellular modem control)
LUCI_DEPENDS:=+cellctl +rpcd +luci-base
LUCI_PKGARCH:=all

include $(TOPDIR)/feeds/luci/luci.mk
