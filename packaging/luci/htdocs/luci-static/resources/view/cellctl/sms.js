'use strict';
'require view';
'require rpc';
'require ui';
'require dom';
'require poll';
'require view.cellctl.helpers as h';

var MODEM_KEY = 'cellctl.sms.modem';
var USSD_POLL_MS = 1500;

function fmtTs(ms) {
	if (!ms) return '—';
	var d = new Date(parseInt(ms, 10));
	return d.toISOString().replace('T', ' ').replace(/\.\d+Z$/, ' UTC');
}

// Code-point-aware truncation. SMS bodies may contain non-BMP
// characters (emoji, some CJK extensions); a naive String.slice
// counts UTF-16 code units and can split surrogate pairs.
function truncate(s, n) {
	if (!s) return '';
	if (s.length <= n) return s;
	var arr = Array.from(s);
	return arr.length > n ? arr.slice(0, n).join('') : s;
}

function statusLabel(st) {
	if (!st) return '';
	if (typeof st === 'string') return st;
	if (st.kind === 'failed') return _('failed: %s').format(st.reason || '');
	return st.kind || '';
}

function renderModemPicker(modems, current, onChange) {
	var sel = E('select', { 'class': 'cbi-input-select' });
	modems.forEach(function (m) {
		sel.appendChild(E('option', { 'value': m.name }, [ h.modemLabel(m) ]));
	});
	sel.value = current;
	sel.addEventListener('change', function () {
		onChange(sel.value);
	});
	return E('div', { 'class': 'cbi-section' }, [
		E('div', {}, [
			E('label', {}, _('Modem: ')),
			sel
		])
	]);
}

// Shared message-table scaffolding: `headers` are <th> labels, and
// `rowCells(m)` returns the <td> contents for one message. Keeps the
// SMS and USSD logs structurally identical so styling/markup changes
// live in one place.
function messageTable(headers, messages, emptyText, rowCells) {
	if (!messages.length)
		return E('em', emptyText);
	var tbl = E('table', { 'class': 'table' }, [
		E('tr', { 'class': 'tr table-titles' }, headers.map(function (label) {
			return E('th', { 'class': 'th' }, label);
		}))
	]);
	messages.forEach(function (m) {
		tbl.appendChild(E('tr', { 'class': 'tr' }, rowCells(m).map(function (cell) {
			// Array-wrap string cells: E() treats a bare string child as
			// innerHTML, so message-derived text (peer, body, status)
			// would be stored XSS. Array children become text nodes.
			// Coerce null/undefined to '' so a missing cell renders empty
			// rather than the literal "null"/"undefined".
			return E('td', { 'class': 'td' }, Array.isArray(cell) ? cell : [ cell == null ? '' : cell ]);
		})));
	});
	return tbl;
}

function renderSmsRows(messages, kind, modem, onChanged) {
	return messageTable(
		[ _('When'), _('Peer'), _('Body'), _('Status'), _('Actions') ],
		messages, _('No messages.'),
		function (m) {
			return [
				fmtTs(m.ts_unix_ms),
				m.peer || '',
				truncate(m.body, 80),
				statusLabel(m.status),
				[
					E('button', {
						'class': 'btn cbi-button-action',
						'click': function () {
							h.callSmsRead(modem, kind, m.id).then(function (full) {
								ui.showModal(_('SMS detail'), [
									E('p', {}, [ _('From: %s').format(full.peer) ]),
									E('p', {}, _('At: %s').format(fmtTs(full.ts_unix_ms))),
									E('pre', {}, [ full.body || '' ]),
									E('div', { 'class': 'right' }, [
										E('button', { 'class': 'btn', 'click': ui.hideModal }, _('Close'))
									])
								]);
							}).catch(function (err) {
								ui.addNotification(null, E('p', {}, [ _('Read failed: %s').format(err.message || err) ]), 'danger');
							});
						}
					}, _('Read')),
					' ',
					E('button', {
						'class': 'btn cbi-button-remove',
						'click': function () {
							h.callSmsDelete(modem, kind, m.id).then(function () {
								ui.addNotification(null, E('p', {}, _('Deleted #%d').format(m.id)), 'info');
								onChanged && onChanged();
							}).catch(function (err) {
								ui.addNotification(null, E('p', {}, [ _('Delete failed: %s').format(err.message || err) ]), 'danger');
							});
						}
					}, _('Delete'))
				]
			];
		});
}

function renderUssdRows(messages, modem, onChanged) {
	return messageTable(
		[ _('When'), _('Direction'), _('Body'), _('Status'), _('Tags'), _('Actions') ],
		messages, _('No USSD activity yet.'),
		function (m) {
			return [
				fmtTs(m.ts_unix_ms),
				m.direction || '',
				truncate(m.body || m.peer || '', 120),
				statusLabel(m.status),
				(m.tags || []).join(', '),
				[
					E('button', {
						'class': 'btn cbi-button-remove',
						'click': function () {
							h.callUssdDelete(modem, m.id).then(function () {
								ui.addNotification(null, E('p', {}, _('Deleted #%d').format(m.id)), 'info');
								onChanged && onChanged();
							}).catch(function (err) {
								ui.addNotification(null, E('p', {}, [ _('Delete failed: %s').format(err.message || err) ]), 'danger');
							});
						}
					}, _('Delete'))
				]
			];
		});
}

function composeSms(getModem, onSent) {
	var to = E('input', { 'type': 'text', 'placeholder': '+14155551212' });
	var body = E('textarea', { 'rows': 3, 'placeholder': _('Body') });
	var ucs2 = E('input', { 'type': 'checkbox' });
	return E('div', { 'class': 'cbi-section' }, [
		E('h3', {}, _('Compose SMS')),
		E('div', {}, [ E('label', {}, _('To: ')), to ]),
		E('div', {}, [ E('label', {}, _('Body:')), body ]),
		E('div', {}, [ E('label', {}, [ ucs2, ' ', _('Force UCS-2 encoding') ]) ]),
		E('div', { 'class': 'right' }, [
			E('button', {
				'class': 'btn cbi-button-positive',
				'type': 'button',
				'click': function () {
					var modem = getModem();
					if (!modem) {
						ui.addNotification(null, E('p', {}, _('Pick a modem first.')), 'danger');
						return;
					}
					return h.callSmsSend(modem, to.value, body.value, ucs2.checked).then(function (resp) {
						ui.addNotification(null, E('p', {}, _('Sent (id %d)').format(resp.id)), 'info');
						body.value = '';
						onSent && onSent();
					}).catch(function (err) {
						ui.addNotification(null, E('p', {}, [ _('Send failed: %s').format(err.message || err) ]), 'danger');
					});
				}
			}, _('Send'))
		])
	]);
}

// Track the active USSD poll so a modem switch (or a stale browser tab
// returning to the foreground) doesn't leave dangling pollers ticking
// against the wrong modem.
var ussdPollHandle = null;

function clearUssdPoll() {
	if (ussdPollHandle) {
		clearTimeout(ussdPollHandle);
		ussdPollHandle = null;
	}
}

// The `refresh` poller registered with the global `poll` list each time
// the view renders. Re-entering the view (navigate away + back) re-runs
// render; without removing the prior registration the list accumulates
// one live poller per visit, all firing RPCs forever.
var activePoller = null;

function pollUssdStatus(modem, sessionId, statusEl, onDone) {
	clearUssdPoll();
	// Defensive: never poll with a missing/zero/non-numeric id. The
	// daemon would reject every request as "missing session_id" or
	// equivalent, and a re-entry from a buggy caller would otherwise
	// spam the bus until tab close. Belongs here even though the
	// caller already guards — pollUssdStatus is the choke point.
	if (typeof sessionId !== 'number' || !sessionId) {
		dom.content(statusEl, E('em', _('No USSD session to poll.')));
		return;
	}
	function step() {
		// The user may navigate away while a session is pending. Once our
		// status box is detached from the document there's nobody to show
		// a result to and the modem RPC is pure waste — stop the chain.
		if (!document.body.contains(statusEl)) {
			ussdPollHandle = null;
			return;
		}
		h.callUssdStatus(modem, sessionId).then(function (resp) {
			var st = (resp && resp.status) || 'pending';
			if (st === 'pending') {
				dom.content(statusEl, E('em', _('Pending… (session %d)').format(sessionId)));
				ussdPollHandle = setTimeout(step, USSD_POLL_MS);
			} else if (st === 'done') {
				dom.content(statusEl, E('div', {}, [
					E('strong', {}, _('Response:')),
					' ',
					E('pre', {}, [ resp.text || '' ])
				]));
				onDone && onDone();
			} else if (st === 'timed_out') {
				dom.content(statusEl, E('em', _('Timed out (session %d).').format(sessionId)));
				onDone && onDone();
			} else {
				dom.content(statusEl, E('em', [ _('Failed: %s').format(resp.reason || st) ]));
				onDone && onDone();
			}
		}).catch(function (err) {
			dom.content(statusEl, E('em', [ _('Status check failed: %s').format(err.message || err) ]));
		});
	}
	step();
}

function composeUssd(getModem, onSent) {
	var code = E('input', { 'type': 'text', 'placeholder': '*100#' });
	var statusEl = E('div', {});
	return E('div', { 'class': 'cbi-section' }, [
		E('h3', {}, _('Compose USSD')),
		E('div', {}, [ E('label', {}, _('Code: ')), code ]),
		E('div', { 'class': 'right' }, [
			E('button', {
				'class': 'btn cbi-button-positive',
				'click': function () {
					var modem = getModem();
					if (!modem) {
						ui.addNotification(null, E('p', {}, _('Pick a modem first.')), 'danger');
						return;
					}
					if (!code.value) {
						ui.addNotification(null, E('p', {}, _('Enter a USSD code.')), 'danger');
						return;
					}
					// Pass undefined (not null) for optional fields:
					// rpc.declare omits undefined; null is sent on the
					// wire and the daemon's `dcs: u8` decoder rejects
					// null. Note: even now that helpers.js sets
					// `reject: true`, this `if (!sid)` guard stays —
					// it's the defense-in-depth that catches a daemon
					// reply that silently lacks session_id (would
					// otherwise loop-poll ussd_status forever, as the
					// log showed before this fix).
					return h.callUssdSend(modem, code.value).then(function (resp) {
						var sid = resp && resp.session_id;
						if (!sid) {
							ui.addNotification(null, E('p', {}, _('USSD send returned no session id.')), 'danger');
							return;
						}
						dom.content(statusEl, E('em', _('Pending… (session %d)').format(sid)));
						pollUssdStatus(modem, sid, statusEl, onSent);
					}).catch(function (err) {
						ui.addNotification(null, E('p', {}, [ _('USSD send failed: %s').format(err.message || err) ]), 'danger');
					});
				}
			}, _('Send'))
		]),
		statusEl
	]);
}

return view.extend({
	render: function () {
		return h.callModems().then(function (resp) {
			var modems = (resp && resp.modems) || [];
			if (!modems.length)
				return E('em', _('No modems registered.'));

			var saved = null;
			try { saved = localStorage.getItem(MODEM_KEY); } catch (e) { /* private mode */ }
			var current = modems.some(function (m) { return m.name === saved; }) ? saved : modems[0].name;

			var inboxBox = E('div', {}, _('Loading…'));
			var outboxBox = E('div', {}, _('Loading…'));
			var ussdBox = E('div', {}, _('Loading…'));

			var lastSig = { inbox: null, outbox: null, ussd: null };

			function getModem() { return current; }

			// Fetch a list, and only re-render `container` when the
			// signature (id/ts/status-ish fields) actually changed — so a
			// 5 s poll that returns identical data doesn't churn the DOM.
			function refreshList(key, container, promise, sigOf, render) {
				promise.then(function (r) {
					var msgs = (r && r.messages) || [];
					var sig = JSON.stringify(msgs.map(sigOf));
					if (sig === lastSig[key]) return;
					lastSig[key] = sig;
					dom.content(container, render(msgs));
				}).catch(function (err) {
					dom.content(container, h.renderError(err));
				});
			}

			function refresh() {
				if (document.visibilityState === 'hidden') return;
				// LuCI's global poll list isn't cleared when the operator
				// navigates to another view, so a registered `refresh` keeps
				// firing sms_list/ussd_list RPCs forever. Once our boxes are
				// detached from the document there's nothing to paint —
				// unregister ourselves (the activePoller dance only covers
				// re-entering *this* view, not leaving for another page).
				if (!document.body.contains(inboxBox)) {
					poll.remove(refresh);
					if (activePoller === refresh) activePoller = null;
					return;
				}
				var modem = current;
				refreshList('inbox', inboxBox,
					h.callSmsList(modem, 'inbox', 100, null),
					function (m) { return [m.id, m.ts_unix_ms, m.tags || []]; },
					function (msgs) { return renderSmsRows(msgs, 'inbox', modem, refresh); });
				refreshList('outbox', outboxBox,
					h.callSmsList(modem, 'outbox', 100, null),
					function (m) { return [m.id, m.ts_unix_ms, m.status]; },
					function (msgs) { return renderSmsRows(msgs, 'outbox', modem, refresh); });
				refreshList('ussd', ussdBox,
					h.callUssdList(modem, 100, null),
					function (m) { return [m.id, m.ts_unix_ms, m.body, m.tags || []]; },
					function (msgs) { return renderUssdRows(msgs, modem, refresh); });
			}

			function onModemChange(name) {
				current = name;
				// A USSD poll started for the previous modem captured its
				// name in closure; cancel it so it can't keep polling the
				// old device and overwrite the status box with stale data.
				clearUssdPoll();
				try { localStorage.setItem(MODEM_KEY, name); } catch (e) { /* ignore */ }
				lastSig = { inbox: null, outbox: null, ussd: null };
				dom.content(inboxBox, _('Loading…'));
				dom.content(outboxBox, _('Loading…'));
				dom.content(ussdBox, _('Loading…'));
				refresh();
			}

			var picker = renderModemPicker(modems, current, onModemChange);

			var view = E([], [
				E('h2', {}, _('SMS & USSD')),
				picker,
				composeSms(getModem, refresh),
				composeUssd(getModem, refresh),
				E('div', { 'class': 'cbi-section' }, [
					E('h3', {}, _('Inbox')),
					inboxBox
				]),
				E('div', { 'class': 'cbi-section' }, [
					E('h3', {}, _('Outbox')),
					outboxBox
				]),
				E('div', { 'class': 'cbi-section' }, [
					E('h3', {}, _('USSD log')),
					ussdBox
				])
			]);

			// Drop the previous visit's poller before registering this
			// render's, so navigating away and back doesn't stack live
			// `refresh` closures on the global poll list.
			if (activePoller) poll.remove(activePoller);
			activePoller = refresh;
			refresh();
			poll.add(refresh, 5);

			return view;
		}).catch(function (err) {
			// callModems now rejects on ubus failure (e.g. daemon down).
			// Without this the whole view render rejects and LuCI shows a
			// bare failure page; render a readable error instead.
			return h.renderError(err);
		});
	},

	handleSaveApply: null,
	handleSave:      null,
	handleReset:     null
});
