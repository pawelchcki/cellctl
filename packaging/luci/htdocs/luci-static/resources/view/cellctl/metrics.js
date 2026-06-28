'use strict';
'require view';
'require rpc';
'require poll';
'require view.cellctl.helpers as h';

var callMetrics = rpc.declare({
	object: 'cellctl',
	method: 'metrics_snapshot',
	expect: { '': {} }
});

function renderMetrics(data) {
	if (!data || !Array.isArray(data.metrics) || data.metrics.length === 0)
		return E('em', _('No metrics emitted yet.'));

	var tbl = E('table', { 'class': 'table' }, [
		E('tr', { 'class': 'tr table-titles' }, [
			E('th', { 'class': 'th' }, _('Metric')),
			E('th', { 'class': 'th' }, _('Kind')),
			E('th', { 'class': 'th' }, _('Value'))
		])
	]);
	data.metrics.forEach(function (m) {
		var v = (m.value !== undefined) ? m.value : (m.value_milli !== undefined ? (m.value_milli / 1000) : '—');
		tbl.appendChild(E('tr', { 'class': 'tr' }, [
			E('td', { 'class': 'td' }, m.name || ''),
			E('td', { 'class': 'td' }, m.kind || ''),
			E('td', { 'class': 'td' }, String(v))
		]));
	});
	return tbl;
}

return view.extend({
	render: function () {
		var view = E([], [
			E('h2', {}, _('cellctl Metrics')),
			E('div', { 'class': 'cbi-section' }, [
				E('div', { 'id': 'cellctl-metrics' }, _('Loading...'))
			])
		]);

		var lastMetrics;
		var refresh = function () {
			if (document.visibilityState === 'hidden') return;
			callMetrics()
				.then(function (value) {
					lastMetrics = h.paint('cellctl-metrics', lastMetrics, { status: 'fulfilled', value: value }, renderMetrics);
				})
				.catch(function (err) {
					lastMetrics = h.paint('cellctl-metrics', lastMetrics, { status: 'rejected', reason: err }, renderMetrics);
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
