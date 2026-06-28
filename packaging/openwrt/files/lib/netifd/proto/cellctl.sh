#!/bin/sh
# cellctl netifd proto handler — thin glue that hands off to the
# cellctl daemon. Every actual addr/route/dns decision lives in Rust
# inside the daemon, which then pushes notify_proto updates directly
# to netifd over ubus. The script's job is purely to wire the netifd
# lifecycle (`ifup` / `ifdown`) into cellctl's ubus surface.

[ -n "$INCLUDE_ONLY" ] || {
	. /lib/functions.sh
	. ../netifd-proto.sh
	init_proto "$@"
}

proto_cellctl_init_config() {
	proto_config_add_string "modem"
}

# Read `option modem` for the netifd config section, then ask the
# cellctl daemon to bind/refresh. Common to setup and renew. Returns
# 0 on success, 1 on missing modem option, 2 on daemon-unreachable.
_proto_cellctl_attach() {
	local cfg="$1" modem=""
	config_load network
	config_get modem "$cfg" modem
	[ -n "$modem" ] || return 1
	ubus call cellctl proto_attach \
		"{\"iface\":\"$cfg\",\"modem\":\"$modem\"}" >/dev/null 2>&1 || return 2
	return 0
}

proto_cellctl_setup() {
	# $1 is the netifd config-section name (e.g. `mobile` — the
	# operator-visible iface). $2 is the kernel netdev (e.g. `eth2`).
	# proto_init_update wants the netdev; every notify_proto / ubus
	# path wants the config name.
	local cfg="$1" ifname="$2"
	# Park netifd in "proto setup completed, link up, awaiting
	# addr/dns updates" state BEFORE telling the daemon. Without an
	# initial proto_send_update netifd considers setup
	# ended-without-result and immediately retries. link=1 (not 0):
	# link=0 reads as a teardown signal and netifd auto-tears the
	# iface down right after we exit setup. proto_set_keep 1 keeps
	# the proto active across the daemon's subsequent updates.
	proto_init_update "$ifname" 1
	proto_set_keep 1
	proto_send_update "$cfg"
	_proto_cellctl_attach "$cfg"
	case $? in
		0) ;;
		1) proto_notify_error "$cfg" NO_MODEM
		   proto_block_restart "$cfg"
		   return 1 ;;
		*) proto_notify_error "$cfg" CELLCTL_UNREACHABLE
		   proto_block_restart "$cfg"
		   return 1 ;;
	esac
}

proto_cellctl_teardown() {
	local cfg="$1"
	# Best-effort detach: the daemon may already be gone (procd stop
	# ordering races). Failure here is not fatal — netifd will tear
	# the iface down on its own.
	ubus call cellctl proto_detach \
		"{\"iface\":\"$cfg\"}" >/dev/null 2>&1
}

# `ubus call network.interface.<iface> renew` (and `ifup -r <iface>`)
# route here. proto_attach is idempotent on the binding and triggers
# an immediate notify_proto with the cached PdpContext.
proto_cellctl_renew() {
	_proto_cellctl_attach "$1"
}

add_protocol cellctl
