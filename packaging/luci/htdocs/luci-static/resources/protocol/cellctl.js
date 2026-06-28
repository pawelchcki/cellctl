'use strict';
'require rpc';
'require form';
'require network';
'require view.cellctl.helpers as h';

// LuCI proto handler for `proto cellctl`. Without this file, LuCI's
// Network → Interfaces page shows the generic "Unsupported protocol
// type. Install protocol extensions..." placeholder for any iface
// that declares `option proto 'cellctl'` in /etc/config/network.
//
// The netifd side (/lib/netifd/proto/cellctl.sh) only consumes one
// UCI option: `modem` — the operator-visible modem name from
// /etc/config/cellctl. Everything else (APN, PDP type, auth, DNS) is
// driven by cellctl's own config, not netifd, so we deliberately do
// NOT expose those here: the daemon would ignore them and surfacing
// them would let the user think they had an effect.

var callModems = rpc.declare({
	object: 'cellctl',
	method: 'modems_list',
	expect: { '': {} },
	reject: true
});

// `mobile`, `mobile_b`, … — operator-named cellular ifaces. The
// pattern just stops LuCI from treating them as virtual link members
// of a bridge or similar.
network.registerPatternVirtual(/^mobile(_.+)?$/);

return network.registerProtocol('cellctl', {
	getI18n: function () {
		return _('cellctl-managed cellular');
	},

	// The kernel netdev that carries the data plane (rmnet / mbim /
	// wwan / …) is created by the modem driver out-of-band; cellctl
	// just publishes addr/route/dns over ubus. No L3 device pre-bind.
	getIfname: function () {
		return this._ubus('l3_device') || null;
	},

	getPackageName: function () {
		return 'cellctl';
	},

	isFloating: function () {
		return true;
	},

	isVirtual: function () {
		return true;
	},

	getDevices: function () {
		return null;
	},

	containsDevice: function (ifname) {
		return (network.getIfnameOf(ifname) == this.getIfname());
	},

	renderFormOptions: function (s) {
		var o = s.taboption('general', form.ListValue, 'modem', _('Modem'),
			_('Which cellctl-managed modem to bind to. Names come from /etc/config/cellctl.'));
		o.rmempty = false;
		o.load = function (section_id) {
			return callModems().then(L.bind(function (resp) {
				var modems = (resp && resp.modems) || [];
				modems.forEach(L.bind(function (m) {
					this.value(m.name, h.modemLabel(m));
				}, this));
				// If the daemon's down or no modems registered yet,
				// still let the operator save the current UCI value
				// — otherwise editing this iface would be impossible
				// during a daemon outage.
				return form.ListValue.prototype.load.apply(this, [section_id]);
			}, this)).catch(L.bind(function () {
				return form.ListValue.prototype.load.apply(this, [section_id]);
			}, this));
		};
	}
});
