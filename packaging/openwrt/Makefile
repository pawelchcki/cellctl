# OpenWrt package recipe — placeholder.
#
# The real Makefile builds with:
#   cargo build --release \
#     --target aarch64-unknown-linux-musl \
#     --no-default-features \
#     --features bin,datadog
#
# Target binary is `target/aarch64-unknown-linux-musl/release/cellctl`.
# Size budget per the addendum: < 800 KiB stripped.

include $(TOPDIR)/rules.mk

PKG_NAME:=cellctl
PKG_VERSION:=0.1.0
PKG_RELEASE:=1
PKG_LICENSE:=Apache-2.0

include $(INCLUDE_DIR)/package.mk

define Package/cellctl
  SECTION:=net
  CATEGORY:=Network
  TITLE:=Cellular modem control daemon (FM350-class)
  DEPENDS:=+libc
endef

define Package/cellctl/install
	$(INSTALL_DIR) $(1)/usr/sbin
	$(INSTALL_BIN) $(PKG_BUILD_DIR)/target/release/cellctl $(1)/usr/sbin/cellctl
	$(INSTALL_DIR) $(1)/etc/init.d
	$(INSTALL_BIN) ./files/cellctl.init $(1)/etc/init.d/cellctl
	$(INSTALL_DIR) $(1)/lib/netifd/proto
	$(INSTALL_BIN) ./files/lib/netifd/proto/cellctl.sh $(1)/lib/netifd/proto/cellctl.sh
endef

$(eval $(call BuildPackage,cellctl))
