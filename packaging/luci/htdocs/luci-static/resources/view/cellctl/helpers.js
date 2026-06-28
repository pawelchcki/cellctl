'use strict';
'require baseclass';
'require rpc';
'require ui';

// `reject: true` is critical: without it LuCI's rpc.declare silently
// resolves to the `expect` default on ubus method failure (e.g. -3
// METHOD_FAILED for invalid args), and the .then handler runs against
// an empty `{}`. This is what made the USSD send → infinite
// ussd_status polling bug invisible — the frontend kept calling
// pollUssdStatus(modem, undefined) because resp.session_id was
// missing from a "successful" promise. The same trap bites the read
// paths: a down daemon would resolve modems_list to `{}` and render an
// empty "No modems registered" table instead of an error, and
// bringup_now would report a phantom "Reconnect requested" on failure.
// Routing every cellctl declare through this factory makes `reject:
// true` impossible to forget.
function callCellctl(method, params) {
	return rpc.declare({
		object: 'cellctl',
		method: method,
		params: params,
		expect: { '': {} },
		reject: true
	});
}

var callModems     = callCellctl('modems_list');
var callBringupNow = callCellctl('bringup_now', [ 'modem' ]);

var callSmsList   = callCellctl('sms_list',   [ 'modem', 'kind', 'limit', 'since_ms' ]);
var callSmsRead   = callCellctl('sms_read',   [ 'modem', 'kind', 'id' ]);
var callSmsSend   = callCellctl('sms_send',   [ 'modem', 'to', 'body', 'ucs2' ]);
var callSmsDelete = callCellctl('sms_delete', [ 'modem', 'kind', 'id' ]);
var callUssdSend   = callCellctl('ussd_send',   [ 'modem', 'code', 'timeout_ms', 'dcs' ]);
var callUssdStatus = callCellctl('ussd_status', [ 'modem', 'session_id' ]);
var callUssdList   = callCellctl('ussd_list',   [ 'modem', 'limit', 'since_ms' ]);
var callUssdDelete = callCellctl('ussd_delete', [ 'modem', 'id' ]);

return baseclass.extend({
	callModems: callModems,
	callBringupNow: callBringupNow,
	callSmsList: callSmsList,
	callSmsRead: callSmsRead,
	callSmsSend: callSmsSend,
	callSmsDelete: callSmsDelete,
	callUssdSend: callUssdSend,
	callUssdStatus: callUssdStatus,
	callUssdList: callUssdList,
	callUssdDelete: callUssdDelete,

	// Operator-facing modem label: name, optionally suffixed with the
	// registered operator and the device's own MSISDN. Shared by the SMS
	// view's picker and the `proto cellctl` interface form so both stay
	// in sync if the format changes.
	modemLabel: function (m) {
		var op = m.operator ? ' — ' + m.operator : '';
		var msisdn = m.msisdn ? ' (' + m.msisdn + ')' : '';
		return m.name + op + msisdn;
	},

	fmt: function (value, fallback) {
		return (value === undefined || value === null) ? (fallback || '—') : String(value);
	},

	fmtUptime: function (secs) {
		if (secs === undefined || secs === null) return '—';
		var s = parseInt(secs, 10);
		if (!isFinite(s) || s < 0) return '—';
		var d = Math.floor(s / 86400); s -= d * 86400;
		var hh = Math.floor(s / 3600); s -= hh * 3600;
		var m = Math.floor(s / 60);    s -= m * 60;
		if (d > 0) return d + 'd ' + hh + 'h ' + m + 'm';
		if (hh > 0) return hh + 'h ' + m + 'm';
		if (m > 0) return m + 'm ' + s + 's';
		return s + 's';
	},

	renderError: function (err) {
		// Array-wrap: a bare string child is assigned via innerHTML, and
		// err.message can echo attacker-supplied input back from the daemon.
		return E('em', [ _('Call failed: %s').format(err && err.message || err) ]);
	},

	sigOf: function (out) {
		var ok = out.status === 'fulfilled';
		var payload = ok ? out.value : (out.reason && out.reason.message || String(out.reason));
		return (ok ? 'ok:' : 'err:') + JSON.stringify(payload);
	},

	// Replaces #id contents only when the rendered signature changed, so an
	// unchanged poll doesn't thrash the DOM.
	paint: function (id, prevSig, out, render) {
		var sig = this.sigOf(out);
		if (sig === prevSig) return prevSig;
		var el = document.getElementById(id);
		if (!el) return prevSig;
		el.replaceChildren(out.status === 'fulfilled' ? render(out.value) : this.renderError(out.reason));
		return sig;
	},

	reconnectButton: function (name) {
		return E('button', {
			'class': 'cbi-button cbi-button-action cellctl-reconnect',
			'click': function (ev) {
				// Capture the button now: ev.currentTarget is reset to null
				// once dispatch ends, so the async .finally() below can't read
				// it. currentTarget is the handler's element (the button),
				// unaffected by where inside it the click landed.
				var btn = ev.currentTarget;
				btn.disabled = true;
				btn.textContent = _('Reconnecting...');
				callBringupNow(name).then(function () {
					ui.addNotification(null, E('p', [ _('Reconnect requested for %s.').format(name) ]), 'info');
				}).catch(function (err) {
					ui.addNotification(null, E('p', [ _('Reconnect %s failed: %s').format(name, err.message || err) ]), 'danger');
				}).finally(function () {
					btn.disabled = false;
					btn.textContent = _('Reconnect');
				});
			}
		}, _('Reconnect'));
	}
});
