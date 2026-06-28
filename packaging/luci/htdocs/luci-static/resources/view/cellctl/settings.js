'use strict';
'require view';
'require form';
'require fs';
'require uci';

// Match a USB port locator (e.g. `2-1.1`, `1-2`, `4-3.1.4`) — what
// the cellctl daemon's `usb_resolve::resolve_at_tty` accepts.
// Excludes interface entries (`2-1.1:1.0`) and root hubs (`usb1`).
var USB_PORT_RE = /^[0-9]+-[0-9]+(\.[0-9]+)*$/;

// List USB ports under `/sys/bus/usb/devices/`. Best-effort — fs.list
// can fail (rpcd ACL not granted on older builds, sysfs unmounted in
// a container, etc.); we just suppress the dropdown and fall back to
// free-form text entry. The placeholder + help text still tell the
// operator what to type.
function listUsbPorts() {
	return fs.list('/sys/bus/usb/devices').then(function (entries) {
		var ports = (entries || [])
			.filter(function (e) { return USB_PORT_RE.test(e.name); })
			.map(function (e) { return e.name; });
		// Sort the way `ls` does so 2-1.1 comes before 2-1.10 — naive
		// string sort works for the common case (single-digit hub
		// chains), and a router with >9 ports per hub is rare enough
		// that we don't pay for a natural-sort here.
		ports.sort();
		return ports;
	}, function () {
		return [];
	});
}

return view.extend({
	load: function () {
		return Promise.all([
			uci.load('cellctl'),
			listUsbPorts()
		]);
	},

	render: function (data) {
		var usbPorts = data[1] || [];

		var m = new form.Map(
			'cellctl',
			_('cellctl Settings'),
			_('Daemon configuration. Saving applies the change and reloads the cellctl service so the new values take effect on the next reconcile tick (no full daemon restart unless tty / state_dir / ubus_socket change).')
		);

		var s = m.section(form.NamedSection, 'main', 'daemon', _('Daemon'));
		s.anonymous = true;

		var o;

		o = s.option(form.Value, 'state_dir', _('State directory'),
			_('Where the daemon persists SMS storage. Each modem nests under <code>&lt;state_dir&gt;/&lt;modem_name&gt;/sms/</code>. Changing this requires a full restart.'));
		o.placeholder = '/var/lib/cellctl';
		o.rmempty = true;

		o = s.option(form.Value, 'ubus_socket', _('ubus socket'),
			_('Path to the OpenWrt ubus socket. Default is <code>/var/run/ubus/ubus.sock</code>.'));
		o.placeholder = '/var/run/ubus/ubus.sock';
		o.rmempty = true;

		var ms = m.section(form.TypedSection, 'modem', _('Modems'),
			_('One section per modem. The section name (e.g. <code>modem0</code>) is the operator-visible name used as the <code>modem</code> arg on ubus calls.'));
		ms.anonymous = false;
		ms.addremove = true;

		// `device` is the only field that has cross-section semantics —
		// the same physical USB port can't drive two daemon instances.
		// We surface available ports as `Value.value()` suggestions
		// (turning the input into a combo with autocomplete) and
		// validate uniqueness across sibling sections in the same Map
		// so the conflict shows up immediately, before save.
		o = ms.option(form.Value, 'device', _('Modem device'),
			usbPorts.length
				? _('USB port locator (sysfs-resolved at startup, survives kernel TTY-enumeration shuffles) or filesystem path (e.g. <code>/dev/ttyUSB12</code>, opened directly). Detection is by leading <code>/</code>. Suggestions below are USB ports detected on this router; pick one or type a path.')
				: _('Either a USB port locator (e.g. <code>2-1.1</code>, sysfs-resolved at startup) or a filesystem path (e.g. <code>/dev/ttyUSB12</code>). Detection is by leading <code>/</code>. The USB-port form survives kernel TTY-enumeration shuffles across reboots; the path form does not.'));
		o.placeholder = usbPorts[0] || '2-1.1';
		o.rmempty = false;
		usbPorts.forEach(function (p) { o.value(p, p); });
		o.validate = function (section_id, value) {
			if (!value) return true;
			// Walk every other modem section's *current form value* (not
			// the saved UCI value) so a duplicate the operator just
			// typed in another section flags here too.
			var siblings = this.section.cfgsections();
			var conflicts = [];
			for (var i = 0; i < siblings.length; i++) {
				var other_id = siblings[i];
				if (other_id === section_id) continue;
				var other = this.formvalue(other_id);
				if (other && other === value) {
					conflicts.push(other_id);
				}
			}
			if (conflicts.length) {
				return _('Device "%s" is already configured on %s — each USB port / device path must be unique.').format(value, conflicts.join(', '));
			}
			return true;
		};

		ms.option(form.Value, 'apn', _('APN'),
			_('Carrier APN sent in <code>+CGDCONT</code>. Empty means "use default" — fails on most carriers, including Orange France. Common values: <code>internet</code>, <code>orange</code>, <code>orange.fr</code>, <code>orange.m2m</code>.'))
			.placeholder = 'internet';

		// Note on exposing the modem as a Linux interface: there is no
		// `netdev` field here anymore. cellctl is now a netifd proto
		// handler — to put this modem under firewall zones / route
		// tables / DNS stitching, add a block like the following to
		// `/etc/config/network` (or use the Network → Interfaces tab):
		//
		//   config interface 'mobile0'
		//       option proto 'cellctl'
		//       option modem '<this-section-name>'
		//
		// `proto cellctl` becomes selectable on the Interfaces tab once
		// this package is installed.

		o = ms.option(form.Flag, 'reconcile', _('Auto-reconcile bringup'),
			_('Run the bringup recipe automatically on every reconcile tick (60 s) when the data session is down. Disable to gate bringup behind explicit <code>cellctl bringup</code> / <code>Reconnect</code> clicks only.'));
		o.default = '1';
		o.rmempty = false;

		ms.option(form.DynamicList, 'override_pre_pdp', _('Override: pre-PDP'),
			_('Operator-supplied AT lines spliced into the bringup recipe AFTER <code>+CGDCONT</code> but BEFORE <code>+EIAAPN</code> / radio cycle. One AT body per entry (no <code>AT</code> prefix needed; the engine adds it). Defaults: expect=OK, on_error=Abort, timeout=30 s. WARNING: an unsafe override (e.g. <code>+CFUN=0</code>) can brick the modem — operator-trusted by definition.'))
			.placeholder = '+QCFG="band",0,0x80000,0,1';

		ms.option(form.DynamicList, 'override_post_register', _('Override: post-registration'),
			_('Operator-supplied AT lines spliced AFTER the modem reports registered but BEFORE <code>+CGACT</code>. Same caveats as pre-PDP.'))
			.placeholder = '+QCFG="ims",1';

		return m.render();
	}
});
