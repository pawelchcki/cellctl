'use strict';
'require view';
'require rpc';
'require poll';
'require view.cellctl.helpers as h';

var callServingCell = rpc.declare({
	object: 'cellctl',
	method: 'status_serving_cell',
	params: [ 'modem' ],
	expect: { '': {} }
});

var callCellHistory = rpc.declare({
	object: 'cellctl',
	method: 'cell_history',
	expect: { cells: [] }
});

function actLabel(act) {
	// 3GPP TS 27.007 §7.3 access technology codes — show the wire value
	// alongside a short label so unknown vendor extensions remain visible.
	var labels = {
		0: 'GSM', 2: 'UTRAN', 3: 'GSM/EDGE', 4: 'UTRAN/HSDPA',
		5: 'UTRAN/HSUPA', 6: 'UTRAN/HSDPA+HSUPA', 7: 'E-UTRAN',
		8: 'EC-GSM-IoT', 9: 'E-UTRAN/NB-S1', 11: 'NR/5GCN',
		12: 'NG-RAN', 13: 'E-UTRA/NR'
	};
	if (act === undefined || act === null) return '—';
	return labels[act] ? labels[act] + ' (' + act + ')' : String(act);
}

function plmnLabel(p) {
	if (!p) return '—';
	var mnc = p.mnc;
	if (p.mnc_three_digit && mnc < 100) {
		mnc = ('00' + mnc).slice(-3);
	} else if (mnc < 10 && !p.mnc_three_digit) {
		mnc = ('0' + mnc).slice(-2);
	}
	return p.mcc + '-' + mnc;
}

function relMs(now, ms) {
	if (!ms) return '—';
	var d = Math.max(0, Math.floor((now - ms) / 1000));
	if (d < 60) return d + 's ago';
	if (d < 3600) return Math.floor(d / 60) + 'm ago';
	if (d < 86400) return Math.floor(d / 3600) + 'h ago';
	return Math.floor(d / 86400) + 'd ago';
}

function renderCellHistory(payload) {
	var cells = (payload && payload.cells) || [];
	if (!cells.length)
		return E('em', _('No cells observed yet — waiting for +CEREG URCs.'));

	var now = Date.now();
	var tbl = E('table', { 'class': 'table' }, [
		E('tr', { 'class': 'tr table-titles' }, [
			E('th', { 'class': 'th' }, _('TAC')),
			E('th', { 'class': 'th' }, _('Cell ID')),
			E('th', { 'class': 'th' }, _('PLMN')),
			E('th', { 'class': 'th' }, _('ACT')),
			E('th', { 'class': 'th' }, _('Sightings')),
			E('th', { 'class': 'th' }, _('First seen')),
			E('th', { 'class': 'th' }, _('Last seen'))
		])
	]);
	cells.forEach(function (c) {
		tbl.appendChild(E('tr', { 'class': 'tr' }, [
			E('td', { 'class': 'td' }, '0x' + c.tac.toString(16).toUpperCase()),
			E('td', { 'class': 'td' }, '0x' + c.cell_id.toString(16).toUpperCase()),
			E('td', { 'class': 'td' }, plmnLabel(c.plmn)),
			E('td', { 'class': 'td' }, actLabel(c.act)),
			E('td', { 'class': 'td' }, String(c.count)),
			E('td', { 'class': 'td' }, relMs(now, c.first_seen_ms)),
			E('td', { 'class': 'td' }, relMs(now, c.last_seen_ms))
		]));
	});
	return tbl;
}

function renderServingCell(payload) {
	var data = payload && payload.data;
	var modem = payload && payload.modem;
	if (!data || data.available === false)
		return E('em', _('No serving cell info yet — daemon is still negotiating.'));

	var rows = [
		[ _('PLMN'),       h.fmt(data.plmn) ],
		[ _('TAC'),        h.fmt(data.tac) ],
		[ _('Cell ID'),    h.fmt(data.cell_id) ],
		[ _('ACT'),        h.fmt(data.act) ],
		[ _('Operator'),   h.fmt(data.operator) ]
	];

	// `pdp_active` is always present once the daemon has run a sweep;
	// `false` distinguishes "no session" from "haven't probed yet".
	if (data.pdp_active !== undefined) {
		rows.push([ _('Data session'), E('span', {}, [
			data.pdp_active ? _('active (CID %d)').format(data.pdp_cid || 1)
			                : _('inactive'),
			' ',
			h.reconnectButton(modem)
		]) ]);
	}
	if (data.ipv4 !== undefined)             rows.push([ _('IPv4'),    h.fmt(data.ipv4) ]);
	if (data.ipv6 !== undefined)             rows.push([ _('IPv6'),    h.fmt(data.ipv6) ]);
	if (data.session_uptime_s !== undefined) rows.push([ _('Session uptime'), h.fmtUptime(data.session_uptime_s) ]);

	var tbl = E('table', { 'class': 'table' });
	rows.forEach(function (r) {
		tbl.appendChild(E('tr', { 'class': 'tr' }, [
			E('td', { 'class': 'td left', 'width': '33%' }, r[0]),
			// Array-wrap: r[1] may be a network-derived string (operator
			// name, PLMN, address); a bare string child is innerHTML.
			E('td', { 'class': 'td left' }, [ r[1] ])
		]));
	});
	return tbl;
}

return view.extend({
	render: function () {
		var headingNode = E('h3', { 'id': 'cellctl-serving-heading' }, _('Serving Cell'));
		var view = E([], [
			E('h2', {}, _('cellctl Overview')),
			E('div', { 'class': 'cbi-section' }, [
				headingNode,
				E('div', { 'id': 'cellctl-serving' }, _('Loading...'))
			]),
			E('div', { 'class': 'cbi-section' }, [
				E('h3', {}, _('Recent cells')),
				E('div', { 'id': 'cellctl-cells' }, _('Loading...'))
			])
		]);

		var lastServing;
		var lastCells;
		var firstModem;
		var refresh = function () {
			if (document.visibilityState === 'hidden') return;
			var withModem = firstModem
				? Promise.resolve(firstModem)
				: h.callModems().then(function (resp) {
					var modems = (resp && resp.modems) || [];
					if (!modems.length) throw new Error(_('No modems registered.'));
					firstModem = modems[0].name;
					var head = document.getElementById('cellctl-serving-heading');
					if (head) head.textContent = _('Serving Cell — %s').format(firstModem);
					return firstModem;
				});
			withModem
				.then(function (modem) {
					return callServingCell(modem).then(function (data) {
						return { status: 'fulfilled', value: { modem: modem, data: data } };
					});
				})
				.then(function (out) {
					lastServing = h.paint('cellctl-serving', lastServing, out, renderServingCell);
				})
				.catch(function (err) {
					var el = document.getElementById('cellctl-serving');
					if (el) el.replaceChildren(h.renderError(err));
				});

			callCellHistory()
				.then(function (cells) {
					lastCells = h.paint('cellctl-cells', lastCells,
						{ status: 'fulfilled', value: { cells: cells } }, renderCellHistory);
				})
				.catch(function (err) {
					lastCells = h.paint('cellctl-cells', lastCells,
						{ status: 'rejected', reason: err }, renderCellHistory);
				});
		};
		refresh();
		poll.add(refresh, 5);

		return view;
	},

	handleSaveApply: null,
	handleSave:      null,
	handleReset:     null
});
