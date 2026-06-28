'use strict';
'require view';
'require ui';
'require view.cellctl.helpers as h';

return view.extend({
	render: function () {
		var box = E('div', {}, _('Loading...'));

		h.callModems().then(function (resp) {
			var modems = (resp && resp.modems) || [];
			if (modems.length === 0) {
				box.replaceChildren(E('em', {}, _('No modems registered.')));
				return;
			}
			var tbl = E('table', { 'class': 'table' }, [
				E('tr', { 'class': 'tr table-titles' }, [
					E('th', { 'class': 'th' }, _('Name')),
					E('th', { 'class': 'th' }, _('Operator')),
					E('th', { 'class': 'th' }, _('PLMN')),
					E('th', { 'class': 'th' }, _('Data')),
					E('th', { 'class': 'th' }, _('IPv4')),
					E('th', { 'class': 'th' }, _('Action'))
				])
			]);
			modems.forEach(function (m) {
				var dataState = m.pdp_active === undefined
					? '—'
					: (m.pdp_active ? _('active') : _('inactive'));
				// Array-wrap network-derived strings (operator name, PLMN,
				// address) so E() text-nodes them instead of innerHTML.
				tbl.appendChild(E('tr', { 'class': 'tr' }, [
					E('td', { 'class': 'td' }, [ m.name || '' ]),
					E('td', { 'class': 'td' }, [ h.fmt(m.operator) ]),
					E('td', { 'class': 'td' }, [ h.fmt(m.plmn) ]),
					E('td', { 'class': 'td' }, dataState),
					E('td', { 'class': 'td' }, [ h.fmt(m.ipv4) ]),
					E('td', { 'class': 'td' }, m.name ? h.reconnectButton(m.name) : '—')
				]));
			});
			box.replaceChildren(tbl);
		}).catch(function (err) {
			box.replaceChildren(h.renderError(err));
		});

		return E([], [
			E('h2', {}, _('Modems')),
			E('div', { 'class': 'cbi-section' }, [ box ])
		]);
	},

	handleSaveApply: null,
	handleSave:      null,
	handleReset:     null
});
