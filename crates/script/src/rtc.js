//# chunk rtc
'use strict';
{
// WebRTC: RTCPeerConnection, data channels and their events. Signaling and
// transport live in Rust (`rtc.rs`, lumen-rtc); this file keeps the order of
// operations and events the specification asks for: every operation runs as
// its own task of the connection's chain, and the engine's events arrive one
// per task through `I.rtcEvent`.
const { I, N } = this;
I.loadChunk('win');
const { KEY, Event, EventTarget, MessageEvent, evClass, dispatch, domErr, getters, defineProps, getHandler, setHandler, needArgs } = I;
const G = globalThis;
const R = N.rtc();
const tag = (...classes) => { for (const C of classes) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true }); };
const handler = (C, ...types) => {
  getters(C.prototype, Object.fromEntries(types.map(t => ['on' + t, [function () { return getHandler(this, t); }, function (f) { setHandler(this, t, f); }]])));
};
const TOKEN = Symbol('rtc');
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
// (Rust strings hold no lone surrogates.)
const wellFormed = s => String(s).toWellFormed();
const fire = (t, ev) => { I.evs(ev).trusted = true; dispatch(t, ev); };

// Tasks of the page's event loop, in order.
const tasks = [];
const task = f => { tasks.push(f); R.task(); };
I.rtcTask = () => { const f = tasks.shift(); if (f) f(); };

const enumOf = (what, dict, key, type, values, fallback) => {
  const v = dict[key];
  if (v === undefined) return fallback;
  const s = String(v);
  if (!values.includes(s)) throw new TypeError(`${what}: Failed to read the '${key}' property from '${type[0]}': The provided value '${s}' is not a valid enum value of type ${type[1]}.`);
  return s;
};
const number = (v, max, bad) => {
  const n = Number(v);
  if (!Number.isFinite(n) || Math.trunc(n) < 0 || Math.trunc(n) > max) throw new TypeError(bad);
  return Math.trunc(n);
};
const dictionary = (v, what, name) => {
  if (v === undefined || v === null) return {};
  if (typeof v !== 'object' && typeof v !== 'function') throw new TypeError(`${what}: The provided value is not of type '${name}'.`);
  return v;
};

// --- descriptions and candidates --------------------------------------------
const SDP_TYPES = ['offer', 'pranswer', 'answer', 'rollback'];
class RTCSessionDescription {
  constructor(init) {
    const d = dictionary(init, "Failed to construct 'RTCSessionDescription'", 'RTCSessionDescriptionInit');
    this[KEY] = {
      type: enumOf("Failed to construct 'RTCSessionDescription'", d, 'type', ['RTCSessionDescriptionInit', 'RTCSdpType'], SDP_TYPES, null),
      sdp: d.sdp === undefined ? '' : String(d.sdp),
    };
  }
  toJSON() { const { type, sdp } = this[KEY]; return type !== null ? { type, sdp } : sdp ? { sdp } : {}; }
}
getters(RTCSessionDescription.prototype, {
  type: [function () { return this[KEY].type; }, function (v) { if (SDP_TYPES.includes(String(v))) this[KEY].type = String(v); }],
  sdp: [function () { return this[KEY].sdp; }, function (v) { this[KEY].sdp = String(v); }],
});

// `candidate:foundation component protocol priority address port typ type …`
const CANDIDATE = /^(?:a=)?candidate:(\S+) (\d+) (\S+) (\d+) (\S+) (\d+) typ (\S+)(.*)$/;
const parseCandidate = line => {
  const m = CANDIDATE.exec(line);
  if (!m || !['host', 'srflx', 'prflx', 'relay'].includes(m[7]) || !['udp', 'tcp'].includes(m[3].toLowerCase())) return {};
  const more = {}, words = m[8].trim().split(/ +/);
  for (let i = 0; i + 1 < words.length; i += 2) more[words[i]] = words[i + 1];
  return {
    foundation: m[1], component: m[2] === '1' ? 'rtp' : m[2] === '2' ? 'rtcp' : null, priority: Number(m[4]), address: m[5],
    protocol: m[3].toLowerCase(), port: Number(m[6]), type: m[7], tcpType: more.tcptype ?? null,
    relatedAddress: more.raddr ?? null, relatedPort: more.rport === undefined ? null : Number(more.rport), ufrag: more.ufrag,
  };
};
// What only the engine knows of a candidate it reports.
let engineFacts = null;
const engineCandidate = (init, facts) => { engineFacts = facts; try { return new RTCIceCandidate(init); } finally { engineFacts = null; } };
class RTCIceCandidate {
  constructor(init) {
    const d = dictionary(init, "Failed to construct 'RTCIceCandidate'", 'RTCIceCandidateInit');
    const { candidate = '', sdpMid = null, sdpMLineIndex = null, usernameFragment = null } = d;
    if (sdpMid === null && sdpMLineIndex === null) throw new TypeError("Failed to construct 'RTCIceCandidate': sdpMid and sdpMLineIndex are both null.");
    const line = String(candidate), k = parseCandidate(line);
    k.candidate = line;
    k.mid = sdpMid === null ? null : String(sdpMid);
    k.index = sdpMLineIndex === null ? null : Number(sdpMLineIndex) & 0xffff;
    k.ufrag = k.ufrag ?? (usernameFragment === null ? null : String(usernameFragment));
    k.relay = engineFacts ? engineFacts.relay ?? null : null;
    k.url = engineFacts ? engineFacts.url : null;
    this[KEY] = k;
  }
  toJSON() {
    const { candidate, mid, index, ufrag } = this[KEY];
    return { candidate, ...(mid !== null && { sdpMid: mid }), ...(index !== null && { sdpMLineIndex: index }), usernameFragment: ufrag ?? '' };
  }
}
getters(RTCIceCandidate.prototype, Object.fromEntries(Object.entries({
  candidate: 'candidate', sdpMid: 'mid', sdpMLineIndex: 'index', foundation: 'foundation', component: 'component', priority: 'priority',
  address: 'address', protocol: 'protocol', port: 'port', type: 'type', tcpType: 'tcpType', relatedAddress: 'relatedAddress',
  relatedPort: 'relatedPort', usernameFragment: 'ufrag', relayProtocol: 'relay', url: 'url',
}).map(([name, key]) => [name, function () { return this[KEY][key] ?? null; }])));

// --- events and errors ------------------------------------------------------
const wantsInit = (name, fields, member, check) => {
  const C = evClass(Event, name, fields, null, {
    before(args, init) {
      needArgs(args, 2, name);
      if (init === null || typeof init !== 'object') throw new TypeError(`Failed to construct '${name}': The provided value is not of type '${name}Init'.`);
      if (member && init[member] === undefined) throw new TypeError(`Failed to construct '${name}': Failed to read the '${member}' property from '${name}Init': Required member is undefined.`);
      if (check) check(init);
    },
  });
  Object.defineProperty(C, 'length', { value: 2 });
  tag(C);
  return C;
};
const RTCPeerConnectionIceEvent = evClass(Event, 'RTCPeerConnectionIceEvent', { candidate: null });
const RTCPeerConnectionIceErrorEvent = wantsInit('RTCPeerConnectionIceErrorEvent', { address: null, port: null, hostCandidate: '', url: '', errorCode: 0, errorText: '' }, 'errorCode');
const RTCDataChannelEvent = wantsInit('RTCDataChannelEvent', { channel: null }, 'channel', init => {
  if (!(init.channel instanceof RTCDataChannel)) throw new TypeError("Failed to construct 'RTCDataChannelEvent': Failed to read the 'channel' property from 'RTCDataChannelEventInit': Failed to convert value to 'RTCDataChannel'.");
});
const RTCErrorEvent = wantsInit('RTCErrorEvent', { error: null }, 'error');
const ERROR_DETAILS = ['data-channel-failure', 'dtls-failure', 'fingerprint-failure', 'hardware-encoder-error', 'hardware-encoder-not-available', 'sctp-failure', 'sdp-syntax-error'];
class RTCError extends DOMException {
  constructor(init, message = '') {
    needArgs(arguments.length, 1, 'RTCError');
    const what = "Failed to construct 'RTCError'";
    const d = dictionary(init, what, 'RTCErrorInit');
    if (d.errorDetail === undefined) throw new TypeError(`${what}: Failed to read the 'errorDetail' property from 'RTCErrorInit': Required member is undefined.`);
    const detail = enumOf(what, d, 'errorDetail', ['RTCErrorInit', 'RTCErrorDetailType'], ERROR_DETAILS);
    super(message, 'OperationError');
    this[KEY] = { errorDetail: detail };
    for (const m of ['sdpLineNumber', 'httpRequestStatusCode', 'sctpCauseCode', 'receivedAlert', 'sentAlert']) this[KEY][m] = d[m] === undefined ? null : Number(d[m]);
  }
}
getters(RTCError.prototype, Object.fromEntries(['errorDetail', 'sdpLineNumber', 'httpRequestStatusCode', 'sctpCauseCode', 'receivedAlert', 'sentAlert'].map(m => [m, function () { return this[KEY][m]; }])));

// --- certificates -----------------------------------------------------------
const droppedCertificates = new FinalizationRegistry(id => R.dropCertificate(id));
class RTCCertificate {
  constructor(token, row) {
    if (token !== TOKEN) illegal('RTCCertificate');
    this[KEY] = { id: Number(row[0]), expires: Number(row[1]), fingerprint: row[2].toLowerCase() };
    droppedCertificates.register(this, this[KEY].id);
  }
  getFingerprints() { return [{ algorithm: 'sha-256', value: this[KEY].fingerprint }]; }
}
getters(RTCCertificate.prototype, { expires() { return this[KEY].expires; } });
Object.defineProperty(RTCCertificate, 'length', { value: 0 });
const DAY = 24 * 3600 * 1000;
const generateCertificate = async algorithm => {
  const what = "Failed to execute 'generateCertificate' on 'RTCPeerConnection': ";
  const d = typeof algorithm === 'string' ? { name: algorithm } : algorithm;
  if (d === null || typeof d !== 'object' || d.name === undefined) throw new TypeError(what + 'Algorithm: name: Missing or not a string');
  const name = String(d.name).toUpperCase();
  if (name === 'ECDSA') {
    if (typeof d.namedCurve !== 'string') throw new TypeError(what + 'EcKeyGenParams: namedCurve: Missing or not a string');
    if (d.namedCurve !== 'P-256') throw domErr('NotSupportedError', what + 'The 1st argument provided is an AlgorithmIdentifier with a supported algorithm name, but the parameters are not supported.');
  } else if (name === 'RSASSA-PKCS1-V1_5') {
    // The engine signs with ECDSA only; every peer accepts that.
    throw domErr('NotSupportedError', what + 'The 1st argument provided is an AlgorithmIdentifier, but the algorithm is not supported.');
  } else throw domErr('NotSupportedError', what + 'Algorithm: Unrecognized name');
  const lifetime = d.expires === undefined ? 30 * DAY : Math.min(Number(d.expires) || 0, 365 * DAY);
  return new RTCCertificate(TOKEN, R.certificate(lifetime));
};

// --- statistics -------------------------------------------------------------
class RTCStatsReport {
  constructor(token, rows) {
    if (token !== TOKEN) illegal('RTCStatsReport');
    const map = new Map(), timestamp = performance.timeOrigin + performance.now();
    for (const row of rows) {
      const stat = { id: row[0], timestamp, type: row[1] };
      for (let i = 2; i < row.length; i += 2) stat[row[i]] = row[i + 1];
      map.set(row[0], stat);
    }
    this[KEY] = map;
  }
  get size() { return this[KEY].size; }
  entries() { return this[KEY].entries(); }
  forEach(f, self) { this[KEY].forEach((v, k) => f.call(self, v, k, this)); }
  get(id) { return this[KEY].get(String(id)); }
  has(id) { return this[KEY].has(String(id)); }
  keys() { return this[KEY].keys(); }
  values() { return this[KEY].values(); }
}
Object.defineProperty(RTCStatsReport, 'length', { value: 0 });
Object.defineProperty(RTCStatsReport.prototype, Symbol.iterator, { value: RTCStatsReport.prototype.entries, writable: true, configurable: true });

// --- transports -------------------------------------------------------------
class RTCIceTransport extends EventTarget {
  constructor(token, pc) { if (token !== TOKEN) illegal('RTCIceTransport'); super(); this[KEY] = { pc, state: 'new', gathering: 'new', locals: [], remotes: [], pair: null }; }
  getLocalCandidates() { return [...this[KEY].locals]; }
  getRemoteCandidates() { return [...this[KEY].remotes]; }
  getSelectedCandidatePair() { const p = this[KEY].pair; return p && { ...p }; }
  getLocalParameters() { return parameters(this[KEY].pc.localDescription); }
  getRemoteParameters() { return parameters(this[KEY].pc.remoteDescription); }
}
const parameters = d => {
  const u = d && /^a=ice-ufrag:(.*?)\r?$/m.exec(d.sdp), p = d && /^a=ice-pwd:(.*?)\r?$/m.exec(d.sdp);
  return u && p ? { usernameFragment: u[1], password: p[1] } : null;
};
getters(RTCIceTransport.prototype, {
  role() { return this[KEY].role ?? 'controlled'; },
  state() { return this[KEY].state; },
  gatheringState() { return this[KEY].gathering; },
});
handler(RTCIceTransport, 'statechange', 'gatheringstatechange', 'selectedcandidatepairchange');
class RTCDtlsTransport extends EventTarget {
  constructor(token, pc) { if (token !== TOKEN) illegal('RTCDtlsTransport'); super(); this[KEY] = { ice: new RTCIceTransport(TOKEN, pc), state: 'new', certificates: [] }; }
  getRemoteCertificates() { return this[KEY].certificates.map(b => b.slice(0)); }
}
getters(RTCDtlsTransport.prototype, { iceTransport() { return this[KEY].ice; }, state() { return this[KEY].state; } });
handler(RTCDtlsTransport, 'statechange', 'error');
class RTCSctpTransport extends EventTarget {
  constructor(token, pc) { if (token !== TOKEN) illegal('RTCSctpTransport'); super(); this[KEY] = { pc, state: 'connecting' }; }
}
getters(RTCSctpTransport.prototype, {
  transport() { return this[KEY].pc[KEY].dtls; },
  state() { return this[KEY].state; },
  maxMessageSize() { const n = sendLimit(this[KEY].pc[KEY]); return n < 0 ? Infinity : n; },
  maxChannels() { return this[KEY].state === 'connected' ? 1024 : null; },
});
handler(RTCSctpTransport, 'statechange');
for (const C of [RTCIceTransport, RTCDtlsTransport, RTCSctpTransport]) Object.defineProperty(C, 'length', { value: 0 });

// --- data channels ----------------------------------------------------------
const MAX_SEND = 262144, MAX_QUEUE = 16 * 1024 * 1024;
// What one message may hold: the peer's limit and ours; -1 before negotiation.
const sendLimit = p => { const n = p.id ? R.maxMessage(p.id) : -1; return n === 0 ? MAX_SEND : Math.min(n, MAX_SEND); };
const utf8Length = s => {
  let n = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    n += c < 0x80 ? 1 : c < 0x800 ? 2 : c >= 0xD800 && c < 0xDC00 ? (i++, 4) : 3;
  }
  return n;
};
class RTCDataChannel extends EventTarget {
  constructor(token, pc, id, init) {
    if (token !== TOKEN) illegal('RTCDataChannel');
    super();
    this[KEY] = { pc, id, state: 'connecting', buffered: 0, low: 0, binaryType: 'arraybuffer', stream: null, ...init };
    pc[KEY].channels.set(id, this);
  }
  close() {
    const k = this[KEY];
    if (k.state === 'closing' || k.state === 'closed') return;
    k.state = 'closing';
    R.closeChannel(k.pc[KEY].id, k.id);
  }
  send(data) {
    const what = "Failed to execute 'send' on 'RTCDataChannel': ";
    if (!arguments.length) throw new TypeError(what + '1 argument required, but only 0 present.');
    const k = this[KEY], p = k.pc[KEY];
    const blob = I.ours.Blob && data instanceof I.ours.Blob;
    const bytes = data instanceof ArrayBuffer || ArrayBuffer.isView(data);
    if (!blob && !bytes) data = wellFormed(data);
    if (k.state !== 'open') throw domErr('InvalidStateError', what + "RTCDataChannel.readyState is not 'open'");
    const size = blob ? data.size : bytes ? data.byteLength : utf8Length(data);
    const limit = sendLimit(p);
    if (size > limit) throw new TypeError(what + 'Trying to send message larger than max-message-size');
    if (k.buffered + size > MAX_QUEUE) throw domErr('OperationError', what + 'RTCDataChannel send queue is full');
    k.buffered += size;
    if (blob) R.sendBytes(p.id, k.id, data[KEY].bytes);
    else if (bytes) R.sendBytes(p.id, k.id, data);
    else R.sendText(p.id, k.id, data);
  }
}
Object.defineProperty(RTCDataChannel, 'length', { value: 0 });
getters(RTCDataChannel.prototype, {
  label() { return this[KEY].label; },
  ordered() { return this[KEY].ordered; },
  maxPacketLifeTime() { return this[KEY].lifetime; },
  maxRetransmits() { return this[KEY].retransmits; },
  protocol() { return this[KEY].protocol; },
  negotiated() { return this[KEY].negotiated; },
  id() { const k = this[KEY], p = k.pc[KEY]; return k.stream ?? (k.stream = p.id ? R.stream(p.id, k.id) ?? null : null); },
  readyState() { return this[KEY].state; },
  bufferedAmount() { return this[KEY].buffered; },
  bufferedAmountLowThreshold: [function () { return this[KEY].low; }, function (v) { this[KEY].low = Number(v) >>> 0; }],
  binaryType: [function () { return this[KEY].binaryType; }, function (v) { v = String(v); if (v === 'blob' || v === 'arraybuffer') this[KEY].binaryType = v; }],
  reliable() { const k = this[KEY]; return k.ordered && k.lifetime === null && k.retransmits === null; },
});
handler(RTCDataChannel, 'open', 'bufferedamountlow', 'error', 'closing', 'close', 'message');
const channelClosed = (ch, why) => {
  const k = ch[KEY];
  if (k.state === 'closed') return;
  k.stream = ch.id;
  if (k.state === 'open') { k.state = 'closing'; fire(ch, new Event('closing')); }
  if (k.state === 'closed') return;
  k.state = 'closed';
  k.pc[KEY].channels.delete(k.id);
  if (why) fire(ch, new RTCErrorEvent('error', { error: new RTCError({ errorDetail: 'sctp-failure', sctpCauseCode: 12 }, why) }));
  fire(ch, new Event('close'));
};

// --- senders, receivers, transceivers ----------------------------------------
// The `mstream` chunk makes tracks and streams (loaded with the first use).
const streams = () => { I.loadChunk('mstream'); return I.mstream; };
const isTrack = v => streams().isTrack(v);
const isStream = v => streams().is(v);
const DIRECTIONS = ['sendrecv', 'sendonly', 'recvonly', 'inactive', 'stopped'];
const nativeId = o => o[KEY].pc[KEY].id;
// `[id, kind, mid, direction, currentDirection, stopped, trackId, cname, ssrc]`
// while the engine knows the transceiver.
const facts = o => { const id = nativeId(o); return id ? R.transceiver(id, o[KEY].tid) || null : null; };
const isRepair = c => c.mimeType.endsWith('/rtx');
const codecList = rows => {
  const out = [];
  for (let i = 0; i < rows.length; i += 5) {
    const audio = rows[i].startsWith('audio/');
    const c = { ...(audio ? { channels: Number(rows[i + 2]) || 1 } : {}), clockRate: Number(rows[i + 1]), mimeType: rows[i] };
    if (rows[i + 3]) c.sdpFmtpLine = rows[i + 3];
    if (rows[i + 4]) c.payloadType = Number(rows[i + 4]);
    out.push(c);
  }
  return out;
};
const capabilities = (kind, args, name, sending) => {
  needArgs(args, 1, 'getCapabilities', name);
  kind = String(kind);
  if (kind !== 'audio' && kind !== 'video') return null;
  const codecs = [];
  for (const c of codecList(R.codecs(kind, sending))) {
    delete c.payloadType;
    // (One entry stands for all repair formats.)
    if (!isRepair(c) || !codecs.some(isRepair)) codecs.push(c);
  }
  return { codecs, headerExtensions: R.headerExtensions(kind).map(uri => ({ direction: 'sendrecv', uri })) };
};
const parametersOf = o => {
  const id = nativeId(o), rows = id ? R.negotiated(id, o[KEY].tid) : [[], [], ''];
  const headerExtensions = [];
  for (let i = 0; i < rows[1].length; i += 2) headerExtensions.push({ encrypted: false, id: Number(rows[1][i]), uri: rows[1][i + 1] });
  return { codecs: codecList(rows[0]), headerExtensions, rtcp: { cname: rows[0].length ? rows[2] : '', reducedSize: rows[0].length > 0 } };
};
// The statistics about one sender or receiver.
const ownStats = async (o, types) => {
  const pc = o[KEY].pc, f = facts(o), all = await pc.getStats(), rows = [];
  for (const s of all.values()) {
    const rtp = 'mid' in s;
    if (!rtp || f && s.mid === f[2] && types.includes(s.type)) rows.push(s);
  }
  return new RTCStatsReport(TOKEN, rows.map(s => [s.id, s.type, ...Object.entries(s).filter(([k]) => k !== 'id' && k !== 'type' && k !== 'timestamp').flat()]));
};
class RTCRtpSender {
  constructor(token, pc, tid, kind) { if (token !== TOKEN) illegal('RTCRtpSender'); this[KEY] = { pc, tid, kind, track: null, streams: [], encodings: [{ active: true }], transaction: null }; }
  static getCapabilities(kind) { return capabilities(kind, arguments.length, 'RTCRtpSender', true); }
  getParameters() {
    const k = this[KEY], transactionId = G.crypto.randomUUID();
    k.transaction = transactionId;
    // (A setter call has to follow in the same task, or read again.)
    task(() => { if (k.transaction === transactionId) k.transaction = undefined; });
    return { ...parametersOf(this), encodings: k.encodings.map(e => ({ active: true, adaptivePtime: false, networkPriority: 'low', priority: 'low', ...e })), transactionId };
  }
  async setParameters(parameters) {
    const k = this[KEY], what = "Failed to execute 'setParameters' on 'RTCRtpSender': ";
    if (!arguments.length) throw new TypeError(what + '1 argument required, but only 0 present.');
    const p = dictionary(parameters, what.slice(0, -2), 'RTCRtpSendParameters');
    for (const [m, from] of [['codecs', 'RTCRtpParameters'], ['headerExtensions', 'RTCRtpParameters'], ['rtcp', 'RTCRtpParameters'], ['encodings', 'RTCRtpSendParameters'], ['transactionId', 'RTCRtpSendParameters']]) {
      if (p[m] === undefined) throw new TypeError(`${what}Failed to read the '${m}' property from '${from}': Required member is undefined.`);
    }
    if (k.pc[KEY].closed || !facts(this)) throw domErr('InvalidStateError', what + 'The transceiver is stopped.');
    if (!k.transaction) throw domErr('InvalidStateError', what + 'getParameters() needs to be called before setParameters().');
    if (p.transactionId !== k.transaction) throw domErr('InvalidModificationError', what + 'Read-only field modified in setParameters().');
    if (!Array.isArray(p.encodings) || p.encodings.length !== k.encodings.length || p.encodings.some((e, i) => e.rid !== k.encodings[i].rid)) throw domErr('InvalidModificationError', what + 'Read-only field modified in setParameters().');
    const encodings = p.encodings.map(e => readEncoding(e, what));
    k.transaction = null;
    k.encodings = encodings;
    R.setEncodings(nativeId(this), k.tid, encodings.map(encodingRow));
  }
  replaceTrack(track) {
    const k = this[KEY], pc = k.pc, what = "Failed to execute 'replaceTrack' on 'RTCRtpSender': ";
    if (!arguments.length) return Promise.reject(new TypeError(what + '1 argument required, but only 0 present.'));
    if (track !== null && !isTrack(track)) return Promise.reject(new TypeError(what + "parameter 1 is not of type 'MediaStreamTrack'."));
    if (track && track.kind !== k.kind) return Promise.reject(new TypeError(what + 'Track kind does not match Sender kind'));
    if (isClosed(pc)) return Promise.reject(domErr('InvalidStateError', what + CLOSED));
    return chain(pc, () => {
      if (!facts(this)) throw domErr('InvalidModificationError', what + 'The transceiver is stopped.');
      setTrack(this, track);
    });
  }
  setStreams(...list) {
    const k = this[KEY], what = "Failed to execute 'setStreams' on 'RTCRtpSender': ";
    if (isClosed(k.pc)) throw domErr('InvalidStateError', what + CLOSED);
    if (!list.every(isStream)) throw new TypeError(what + "parameter 1 is not of type 'MediaStream'.");
    k.streams = [...new Set(list)];
    R.setStreams(nativeId(this), k.tid, k.streams.map(s => s.id));
    negotiation(k.pc);
  }
  getStats() { return ownStats(this, ['outbound-rtp', 'remote-inbound-rtp']); }
}
const setTrack = (sender, track) => {
  const k = sender[KEY];
  k.track = track;
  R.setTrack(nativeId(sender), k.tid, track ? streams().handle(track) : 0, track ? track.id : '');
};
const readEncoding = (d, what) => {
  const e = { active: d.active === undefined || !!d.active };
  if (d.rid !== undefined) e.rid = String(d.rid);
  const positive = (m, min) => {
    if (d[m] === undefined) return;
    const n = Number(d[m]);
    if (!Number.isFinite(n)) throw new TypeError(`${what}Failed to read the '${m}' property from 'RTCRtpEncodingParameters': The provided value is non-finite.`);
    if (n < min) throw new RangeError(m === 'scaleResolutionDownBy' ? `${what}Attempted to set RtpParameters scale_resolution_down_by to an invalid value. scale_resolution_down_by must be >= 1.0` : `${what}${m} needs to be >= ${min}.`);
    e[m] = n;
  };
  positive('maxBitrate', 0);
  positive('maxFramerate', 0);
  positive('scaleResolutionDownBy', 1);
  return e;
};
const encodingRow = e => [e.rid ?? '', e.active ? 1 : 0, e.maxBitrate ?? -1, e.maxFramerate ?? -1, e.scaleResolutionDownBy ?? 1].map(String);
class RTCRtpReceiver {
  constructor(token, pc, tid, kind, track) { if (token !== TOKEN) illegal('RTCRtpReceiver'); this[KEY] = { pc, tid, kind, track }; }
  static getCapabilities(kind) { return capabilities(kind, arguments.length, 'RTCRtpReceiver', false); }
  getParameters() {
    const p = { ...parametersOf(this), encodings: [] };
    if (!p.rtcp.cname) delete p.rtcp.cname;
    return p;
  }
  // Milliseconds to keep what arrives, at least.
  get jitterBufferTarget() { return this[KEY].hold ?? null; }
  set jitterBufferTarget(v) {
    const k = this[KEY], what = "Failed to set the 'jitterBufferTarget' property on 'RTCRtpReceiver': ";
    if (v === undefined) v = null;
    if (v !== null) {
      v = Number(v);
      if (!Number.isFinite(v)) throw new TypeError(what + 'The provided double value is non-finite.');
      if (v < 0 || v > 4000) throw new RangeError(what + 'jitterBufferTarget is out of expected range 0 to 4000 ms');
    }
    k.hold = v;
    streams().hold(k.track, v ?? 0);
  }
  getStats() { return ownStats(this, ['inbound-rtp', 'remote-outbound-rtp']); }
  getContributingSources() { return []; }
  getSynchronizationSources() {
    const id = nativeId(this), s = id ? R.sourceInfo(id, this[KEY].tid) : [];
    if (!s.length || s[2] > 10000) return [];
    const out = { rtpTimestamp: s[1], source: s[0], timestamp: performance.timeOrigin + performance.now() - s[2] };
    if (s[3] >= 0) out.audioLevel = s[3] >= 127 ? 0 : 10 ** (-s[3] / 20);
    return [out];
  }
}
for (const C of [RTCRtpSender, RTCRtpReceiver]) {
  // (RTCP always shares the transport, and tones cannot be sent.)
  getters(C.prototype, { track() { return this[KEY].track; }, transport() { const f = facts(this); return f && f[2] !== null && this[KEY].pc[KEY].dtls || null; }, rtcpTransport() { return null; } });
  Object.defineProperty(C, 'length', { value: 0 });
}
class RTCRtpTransceiver {
  constructor(token, pc, tid, kind) {
    if (token !== TOKEN) illegal('RTCRtpTransceiver');
    const [handle, id] = R.receivedTrack(pc[KEY].id, tid);
    const track = streams().wrapTrack(Number(handle), { kind, id, label: 'remote ' + kind });
    pc[KEY].byId.set(tid, this);
    this[KEY] = { pc, tid, kind, sender: new RTCRtpSender(TOKEN, pc, tid, kind), receiver: new RTCRtpReceiver(TOKEN, pc, tid, kind, track), stopped: false, streams: [] };
  }
  stop() {
    const k = this[KEY];
    if (isClosed(k.pc)) throw domErr('InvalidStateError', "Failed to execute 'stop' on 'RTCRtpTransceiver': " + CLOSED);
    if (k.stopped) return;
    k.stopped = true;
    R.stopTransceiver(nativeId(this), k.tid);
    negotiation(k.pc);
  }
  setCodecPreferences(codecs) {
    const k = this[KEY], what = "Failed to execute 'setCodecPreferences' on 'RTCRtpTransceiver': ";
    const all = codecList(R.codecs(k.kind, false)), payloads = [];
    const repair = [...codecs].some(c => String(c.mimeType).toLowerCase() === 'video/rtx');
    for (const c of codecs) {
      const match = all.find(a => a.mimeType.toLowerCase() === String(c.mimeType).toLowerCase() && a.clockRate === c.clockRate && (a.channels ?? 1) === (c.channels ?? 1) && (a.sdpFmtpLine ?? '') === (c.sdpFmtpLine ?? ''));
      if (!match) throw domErr('InvalidModificationError', what + 'Invalid codec preferences: Missing codec from codec capabilities.');
      if (isRepair(match) || payloads.includes(match.payloadType)) continue;
      payloads.push(match.payloadType);
      const next = all[all.indexOf(match) + 1];
      if (repair && next && isRepair(next)) payloads.push(next.payloadType);
    }
    if (repair && !payloads.length) throw domErr('InvalidModificationError', what + 'Invalid codec preferences: codec list must have a non RTX, RED, FEC or Comfort Noise entry.');
    if (nativeId(this)) R.setCodecs(nativeId(this), k.tid, payloads);
  }
  getHeaderExtensionsToNegotiate() { return R.headerExtensions(this[KEY].kind).map(uri => ({ direction: 'sendrecv', uri })); }
  getNegotiatedHeaderExtensions() { const used = parametersOf(this).headerExtensions.map(e => e.uri); return R.headerExtensions(this[KEY].kind).map(uri => ({ direction: used.includes(uri) ? 'sendrecv' : 'stopped', uri })); }
}
getters(RTCRtpSender.prototype, { dtmf() { return null; } });
Object.defineProperty(RTCRtpTransceiver, 'length', { value: 0 });
getters(RTCRtpTransceiver.prototype, {
  mid() { const f = facts(this); return f ? f[2] : null; },
  sender() { return this[KEY].sender; },
  receiver() { return this[KEY].receiver; },
  stopped() { return this[KEY].stopped; },
  direction: [function () { const k = this[KEY]; if (k.stopped) return 'stopped'; const f = facts(this); return f ? f[3] : 'stopped'; }, function (v) {
    const k = this[KEY];
    v = String(v);
    if (!DIRECTIONS.includes(v)) return;
    const what = "Failed to set the 'direction' property on 'RTCRtpTransceiver': ";
    if (v === 'stopped') throw new TypeError(what + 'Invalid RTCRtpTransceiverDirection.');
    if (isClosed(k.pc) || k.stopped) throw domErr('InvalidStateError', what + 'The transceiver is stopped.');
    if (this.direction === v) return;
    R.setDirection(nativeId(this), k.tid, v);
    negotiation(k.pc);
  }],
  currentDirection() { const f = facts(this); return f ? f[4] : 'stopped'; },
});
const RTCTrackEvent = wantsInit('RTCTrackEvent', { receiver: null, track: null, streams: null, transceiver: null }, null, init => {
  for (const [m, C] of [['receiver', RTCRtpReceiver], ['track', null], ['transceiver', RTCRtpTransceiver]]) {
    const at = `Failed to construct 'RTCTrackEvent': Failed to read the '${m}' property from 'RTCTrackEventInit': `;
    if (init[m] === undefined) throw new TypeError(at + 'Required member is undefined.');
    if (C ? !(init[m] instanceof C) : !isTrack(init[m])) throw new TypeError(`${at}Failed to convert value to '${C ? C.name : 'MediaStreamTrack'}'.`);
  }
  if (init.streams === undefined) init = { ...init, streams: [] };
});
const MediaStreamEvent = evClass(Event, 'MediaStreamEvent', { stream: null });

// The page's objects for the engine's transceivers.
const sync = pc => {
  const k = pc[KEY], ids = R.transceivers(k.id);
  for (const [tid, kind] of ids) {
    if (!k.byId.has(Number(tid))) k.transceivers.push(new RTCRtpTransceiver(TOKEN, pc, Number(tid), kind));
  }
  k.transceivers = k.transceivers.filter(t => {
    if (ids.some(([tid]) => Number(tid) === t[KEY].tid)) return true;
    t[KEY].stopped = true;
    t[KEY].sender[KEY].track = null;
    return false;
  });
};
// Received tracks come and go: updates streams and makes the events of new
// tracks (returned: the signaling state's event goes first).
const receive = pc => {
  const k = pc[KEY], events = [], later = [];
  for (const [tid, added, ...ids] of R.trackChanges(k.id)) {
    const t = k.byId.get(Number(tid));
    if (!t) continue;
    const track = t[KEY].receiver.track, M = streams();
    const before = t[KEY].streams, now = [], fresh = [];
    if (added === '1') {
      for (const id of ids) {
        let s = k.remote.get(id);
        if (!s) { s = M.newStream([track], id); k.remote.set(id, s); fresh.push(s); } else if (!s.getTracks().includes(track)) M.add(s, track);
        now.push(s);
      }
    }
    for (const s of before) {
      if (now.includes(s)) continue;
      later.push(() => M.remove(s, track));
      // (Chrome announces no `removestream` for the last track.)
      if (s.getTracks().every(o => o === track)) k.remote.delete(s.id);
    }
    const first = added === '1' && !t[KEY].shown;
    t[KEY].streams = now;
    t[KEY].shown = added === '1';
    for (const stream of fresh) events.push(() => fire(pc, new MediaStreamEvent('addstream', { stream })));
    if (first) events.push(() => fire(pc, new RTCTrackEvent('track', { receiver: t[KEY].receiver, track, streams: now, transceiver: t })));
  }
  return [...events, ...later];
};
const addTransceiver = (pc, kind, init) => {
  const { direction = 'sendrecv', track = null, list = [], encodings = [{ active: true }], byTrack = false } = init;
  const k = pc[KEY];
  const tid = failed(R.addTransceiver(k.id, kind, direction, track ? streams().handle(track) : 0, track ? track.id : '', list.map(s => s.id), encodings.map(encodingRow), byTrack), 'addTransceiver');
  const t = new RTCRtpTransceiver(TOKEN, pc, tid, kind);
  Object.assign(t[KEY].sender[KEY], { track, streams: list, encodings });
  k.transceivers.push(t);
  return t;
};
// `offerToReceiveAudio`/`offerToReceiveVideo` of the old API.
const offerToReceive = (pc, options) => {
  for (const [m, kind] of [['offerToReceiveAudio', 'audio'], ['offerToReceiveVideo', 'video']]) {
    if (options[m] === undefined) continue;
    const all = pc[KEY].transceivers.filter(t => t[KEY].kind === kind && !t[KEY].stopped);
    if (!options[m]) {
      for (const t of all) t.direction = t.direction === 'sendrecv' ? 'sendonly' : t.direction === 'recvonly' ? 'inactive' : t.direction;
    } else if (!all.some(t => t.direction === 'sendrecv' || t.direction === 'recvonly')) {
      const s = all.find(t => t.direction === 'sendonly');
      if (s) s.direction = 'sendrecv'; else addTransceiver(pc, kind, { direction: 'recvonly' });
    }
  }
};

// --- connections ------------------------------------------------------------
const CLOSED = "The RTCPeerConnection's signalingState is 'closed'.";
const defaults = { bundlePolicy: 'balanced', certificates: [], iceCandidatePoolSize: 0, iceServers: [], iceTransportPolicy: 'all', rtcpMuxPolicy: 'require' };
// What a page can observe of a `RTCConfiguration`, and the native form of it.
const readConfiguration = (init, what) => {
  const d = dictionary(init, what, 'RTCConfiguration');
  const names = 'RTCConfiguration';
  const out = { ...defaults, iceServers: [], certificates: [] };
  out.bundlePolicy = enumOf(what, d, 'bundlePolicy', [names, 'RTCBundlePolicy'], ['balanced', 'max-compat', 'max-bundle'], 'balanced');
  if (d.certificates !== undefined) {
    for (const c of d.certificates) {
      if (!(c instanceof RTCCertificate)) throw new TypeError(`${what}: Failed to read the 'certificates' property from '${names}': Failed to convert value to 'RTCCertificate'.`);
      if (c.expires <= Date.now()) throw domErr('InvalidAccessError', `${what}: Expired certificate(s).`);
      out.certificates.push(c);
    }
  }
  if (d.iceCandidatePoolSize !== undefined) out.iceCandidatePoolSize = number(d.iceCandidatePoolSize, 255, `${what}: Failed to read the 'iceCandidatePoolSize' property from '${names}': Value is outside the 'octet' value range.`);
  const servers = [];
  if (d.iceServers !== undefined) {
    if (d.iceServers === null || typeof d.iceServers !== 'object' || typeof d.iceServers[Symbol.iterator] !== 'function') throw new TypeError(`${what}: Failed to read the 'iceServers' property from '${names}': The provided value cannot be converted to a sequence.`);
    for (const s of d.iceServers) {
      const given = s && s.urls !== undefined ? s.urls : s && s.url;
      if (given === undefined) throw new TypeError(`${what}: Malformed RTCIceServer`);
      const urls = typeof given === 'object' && given !== null && typeof given[Symbol.iterator] === 'function' ? [...given].map(String) : [String(given)];
      const { username, credential } = s;
      const server = { credential: credential === undefined ? '' : String(credential), urls, username: username === undefined ? '' : String(username) };
      if (!urls.length) throw domErr('SyntaxError', `${what}: ICE server parsing failed: Empty uri.`);
      for (const url of urls) {
        checkServer(url, username === undefined || credential === undefined, !server.username || !server.credential, what);
        servers.push(wellFormed(url), wellFormed(server.username), wellFormed(server.credential));
      }
      out.iceServers.push(server);
    }
  }
  out.iceTransportPolicy = enumOf(what, d, 'iceTransportPolicy', [names, 'RTCIceTransportPolicy'], ['all', 'relay'], 'all');
  out.rtcpMuxPolicy = enumOf(what, d, 'rtcpMuxPolicy', [names, 'RTCRtcpMuxPolicy'], ['negotiate', 'require'], 'require');
  return { out, servers, relay: out.iceTransportPolicy === 'relay' };
};
const checkServer = (url, missing, empty, what) => {
  const bad = why => { throw domErr('SyntaxError', `${what}: ${why}`); };
  const m = /^([a-z][a-z0-9+.-]*):([^?#]*)(?:\?([^#]*))?$/i.exec(url);
  if (!m) bad(`'${url}' is not a valid URL.`);
  const scheme = m[1].toLowerCase(), turn = scheme === 'turn' || scheme === 'turns';
  if (!turn && scheme !== 'stun' && scheme !== 'stuns') bad(`'${url}' is not a valid stun or turn URL.`);
  if (!turn && m[3] !== undefined) bad(`'${url}' is not a valid stun or turn URL.`);
  if (turn && missing) throw domErr('InvalidAccessError', `${what}: Both username and credential are required when the URL scheme is "turn" or "turns".`);
  if (m[3] !== undefined && !/^transport=(udp|tcp)$/i.test(m[3])) bad('ICE server parsing failed: Transport parameter should always be udp or tcp.');
  const h = /^(\[[0-9a-f:.]+\]|[^:]*)(?::(.*))?$/i.exec(m[2]);
  if (!h || !/^[\w.\-[\]:]+$/.test(h[1])) bad('ICE server parsing failed: Invalid hostname format');
  if (h[2] !== undefined && (!/^\d+$/.test(h[2]) || +h[2] < 1 || +h[2] > 65535)) bad('ICE server parsing failed: Invalid port');
  if (turn && empty) throw domErr('InvalidAccessError', `${what}: ICE server parsing failed: TURN server with empty username or password`);
};

// Connections by number. One that has a transport stays alive until it is
// closed, like one with pending events in Chrome; the others go with the
// last reference.
const connections = new Map();
const active = new Set();
const dropped = new FinalizationRegistry(id => { connections.delete(id); R.release(id); });
const connection = id => { const w = connections.get(id); return w && w.deref(); };

const isClosed = pc => pc[KEY].closed;
// The operations chain (W3C §4.4.1.2): one operation at a time, each a task.
const run = pc => {
  const k = pc[KEY];
  if (k.running || !k.chain.length) return;
  k.running = true;
  const { step, resolve, reject } = k.chain.shift();
  task(() => {
    // An operation interrupted by `close()` never settles.
    if (k.closed) return;
    try { resolve(step()); } catch (e) { reject(e); }
    // Whatever the page does in reaction comes before the next operation.
    task(() => { k.running = false; if (k.chain.length) run(pc); else if (k.check) { k.check = false; negotiation(pc); } });
  });
};
const chain = (pc, step) => new Promise((resolve, reject) => { pc[KEY].chain.push({ step, resolve, reject }); run(pc); });

// "Update the negotiation-needed flag" (W3C §4.7.3).
const negotiation = pc => {
  const k = pc[KEY];
  if (k.closed) return;
  if (k.running || k.chain.length) { k.check = true; return; }
  task(() => {
    if (k.closed) return;
    if (k.running || k.chain.length) { k.check = true; return; }
    if (R.signaling(k.id) !== 'stable') return;
    if (!R.needsNegotiation(k.id)) { k.needed = false; return; }
    if (k.needed) return;
    k.needed = true;
    fire(pc, new Event('negotiationneeded'));
  });
};
const failed = (r, method) => {
  if (Array.isArray(r)) throw domErr(r[0], `Failed to execute '${method}' on 'RTCPeerConnection': ${r[1]}`);
  return r;
};
const closedError = method => domErr('InvalidStateError', `Failed to execute '${method}' on 'RTCPeerConnection': ${CLOSED}`);
// Promises with the callbacks of the old API.
const legacy = (promise, done, fail) => {
  if (typeof done !== 'function') return promise;
  promise.then(done, typeof fail === 'function' ? fail : () => {});
  return Promise.resolve();
};
const applied = (pc, before) => {
  const k = pc[KEY], now = R.signaling(k.id);
  active.add(pc);
  sync(pc);
  for (const t of k.transceivers) if (/^send/.test(t.currentDirection)) t[KEY].sent = true;
  if (!k.sctp && R.maxMessage(k.id) >= 0 || !k.sctp && /^m=application [1-9]/m.test((pc.localDescription || {}).sdp || '')) k.sctp = new RTCSctpTransport(TOKEN, pc);
  const events = receive(pc);
  if (now !== before) fire(pc, new Event('signalingstatechange'));
  for (const f of events) if (!k.closed) f();
  if (k.closed) return;
  if (now === 'stable') { k.needed = false; negotiation(pc); }
};
const describe = (pc, which) => {
  const k = pc[KEY];
  // (The last descriptions stay readable after `close()`.)
  const d = k.closed ? k.last[which] : R.description(k.id, which);
  if (!d.length) return null;
  const old = k.shown[which];
  if (old && old[KEY].type === d[0] && old[KEY].sdp === d[1]) return old;
  return k.shown[which] = new RTCSessionDescription({ type: d[0], sdp: d[1] });
};
const readDescription = (init, method) => {
  const what = `Failed to execute '${method}' on 'RTCPeerConnection'`;
  const d = dictionary(init, what, 'RTCSessionDescriptionInit');
  const type = d instanceof RTCSessionDescription ? d.type ?? undefined : d.type;
  return {
    type: enumOf(what, { type }, 'type', ['RTCSessionDescriptionInit', 'RTCSdpType'], SDP_TYPES, ''),
    sdp: d.sdp === undefined || d.sdp === null ? '' : wellFormed(d.sdp),
  };
};

class RTCPeerConnection extends EventTarget {
  constructor(configuration) {
    super();
    const what = "Failed to construct 'RTCPeerConnection'";
    const { out, servers, relay } = readConfiguration(configuration, what);
    const cert = out.certificates.length ? out.certificates[0][KEY].id : 0;
    const id = R.open(servers, relay, cert);
    if (id < 0) throw domErr('UnknownError', `${what}: Cannot create so many PeerConnections`);
    if (id === 0) throw domErr('NotSupportedError', `${what}: WebRTC is not available.`);
    this[KEY] = {
      id, config: out, closed: false, chain: [], running: false, check: false, needed: false, shown: [], last: [[], [], [], []],
      ice: 'new', connection: 'new', gathering: 'new', channels: new Map(), sctp: null, dtls: new RTCDtlsTransport(TOKEN, this), stats: new Map(), requests: 0,
      transceivers: [], byId: new Map(), remote: new Map(),
    };
    connections.set(id, new WeakRef(this));
    dropped.register(this, id, this[KEY]);
  }
  createOffer(a, b, c) {
    const options = typeof a === 'function' ? c : a;
    const restart = !!(options && options.iceRestart);
    if (isClosed(this)) return legacy(Promise.reject(closedError('createOffer')), typeof a === 'function' && a, b);
    return legacy(chain(this, () => {
      if (options) offerToReceive(this, options);
      return { type: 'offer', sdp: failed(R.createOffer(this[KEY].id, restart), 'createOffer') };
    }), a, b);
  }
  createAnswer(a, b) {
    if (isClosed(this)) return legacy(Promise.reject(closedError('createAnswer')), typeof a === 'function' && a, b);
    return legacy(chain(this, () => ({ type: 'answer', sdp: failed(R.createAnswer(this[KEY].id), 'createAnswer') })), a, b);
  }
  setLocalDescription(description, done, fail) {
    const k = this[KEY], method = 'setLocalDescription';
    let d;
    try { d = readDescription(description, method); } catch (e) { return legacy(Promise.reject(e), done, fail); }
    if (k.closed) return legacy(Promise.reject(closedError(method)), done, fail);
    return legacy(chain(this, () => {
      const before = R.signaling(k.id), answering = before === 'have-remote-offer' || before === 'have-local-pranswer';
      const { type } = d;
      if ((type === 'answer' || type === 'pranswer') !== answering && type && type !== 'rollback') throw domErr('InvalidStateError', `Failed to execute '${method}' on 'RTCPeerConnection': The type of the description does not match the expected signaling state.`);
      failed(R.setLocal(k.id, type, type ? d.sdp : ''), method);
      k.dtls[KEY].ice[KEY].role ??= answering ? 'controlled' : 'controlling';
      applied(this, before);
    }), done, fail);
  }
  setRemoteDescription(description, done, fail) {
    const k = this[KEY], method = 'setRemoteDescription';
    if (!arguments.length) return Promise.reject(new TypeError(`Failed to execute '${method}' on 'RTCPeerConnection': 1 argument required, but only 0 present.`));
    let d;
    try { d = readDescription(description, method); } catch (e) { return legacy(Promise.reject(e), done, fail); }
    if (k.closed) return legacy(Promise.reject(closedError(method)), done, fail);
    return legacy(chain(this, () => {
      if (!d.type) throw domErr('OperationError', `Failed to execute '${method}' on 'RTCPeerConnection': Failed to parse SessionDescription.  `);
      const before = R.signaling(k.id);
      failed(R.setRemote(k.id, d.type, d.sdp), method);
      applied(this, before);
    }), done, fail);
  }
  addIceCandidate(candidate, done, fail) {
    const k = this[KEY], what = "Failed to execute 'addIceCandidate' on 'RTCPeerConnection': ";
    let line = '', mid = null, index = null, ufrag = null;
    try {
      const d = dictionary(candidate, what.slice(0, -2), 'RTCIceCandidateInit');
      line = d.candidate === undefined ? '' : wellFormed(d.candidate);
      if (d.sdpMid !== undefined && d.sdpMid !== null) mid = wellFormed(d.sdpMid);
      if (d.sdpMLineIndex !== undefined && d.sdpMLineIndex !== null) index = Number(d.sdpMLineIndex) & 0xffff;
      if (d.usernameFragment !== undefined && d.usernameFragment !== null) ufrag = wellFormed(d.usernameFragment);
      if (line && mid === null && index === null) throw new TypeError(what + 'Candidate missing values for both sdpMid and sdpMLineIndex');
    } catch (e) { return legacy(Promise.reject(e), done, fail); }
    if (k.closed) return legacy(Promise.reject(closedError('addIceCandidate')), done, fail);
    return legacy(chain(this, () => {
      failed(R.addCandidate(k.id, line, mid, index, ufrag), 'addIceCandidate');
      if (line) k.dtls[KEY].ice[KEY].remotes.push(new RTCIceCandidate({ candidate: line, sdpMid: mid, sdpMLineIndex: index ?? 0, usernameFragment: ufrag }));
    }), done, fail);
  }
  restartIce() { const k = this[KEY]; if (!k.closed) { R.restart(k.id); negotiation(this); } }
  getConfiguration() {
    const { config } = this[KEY];
    return { ...config, certificates: [...config.certificates], iceServers: config.iceServers.map(s => ({ ...s, urls: [...s.urls] })) };
  }
  setConfiguration(configuration) {
    const k = this[KEY], what = "Failed to execute 'setConfiguration' on 'RTCPeerConnection'";
    if (k.closed) throw domErr('InvalidStateError', `${what}: ${CLOSED}`);
    const { out, servers, relay } = readConfiguration(configuration, what);
    const same = out.certificates.length === 0 || out.certificates.length === k.config.certificates.length && out.certificates.every((c, i) => c === k.config.certificates[i]);
    if (!same || out.bundlePolicy !== k.config.bundlePolicy || out.rtcpMuxPolicy !== k.config.rtcpMuxPolicy) throw domErr('InvalidModificationError', `${what}: Attempted to modify the PeerConnection's configuration in an unsupported way.`);
    out.certificates = k.config.certificates;
    k.config = out;
    R.configure(k.id, servers, relay);
  }
  createDataChannel(label, init) {
    const k = this[KEY], what = "Failed to execute 'createDataChannel' on 'RTCPeerConnection'";
    if (!arguments.length) throw new TypeError(`${what}: 1 argument required, but only 0 present.`);
    label = wellFormed(label);
    const d = dictionary(init, what, 'RTCDataChannelInit');
    const short = m => d[m] === undefined ? null : number(d[m], 65535, `${what}: Failed to read the '${m}' property from 'RTCDataChannelInit': Value is outside the 'unsigned short' value range.`);
    const id = short('id'), lifetime = short('maxPacketLifeTime'), retransmits = short('maxRetransmits');
    const negotiated = !!d.negotiated, ordered = d.ordered === undefined || !!d.ordered, protocol = d.protocol === undefined ? '' : wellFormed(d.protocol);
    if (k.closed) throw closedError('createDataChannel');
    const bad = why => { throw new TypeError(`${what}: RTCDataChannel ${why}`); };
    if (utf8Length(label) > 65535) bad('label too long');
    if (utf8Length(protocol) > 65535) bad('protocol too long');
    if (lifetime !== null && retransmits !== null) bad('cannot have both max retransmits and max lifetime');
    if (negotiated && id === null) bad('must have id set if negotiated is true');
    if (negotiated && id === 65535) bad('cannot have id > 65534');
    const n = failed(R.createChannel(k.id, label, protocol, [ordered ? 0 : 1, lifetime ?? -1, retransmits ?? -1, negotiated ? id : -1]), 'createDataChannel');
    const channel = new RTCDataChannel(TOKEN, this, n, { label, protocol, ordered, lifetime, retransmits, negotiated });
    negotiation(this);
    return channel;
  }
  getStats(selector) {
    const k = this[KEY];
    if (typeof selector === 'function') return legacy(this.getStats(), selector);
    // A closed connection still has its last report.
    if (k.closed) return Promise.resolve(new RTCStatsReport(TOKEN, []));
    if (selector !== undefined && selector !== null) {
      const o = k.transceivers.flatMap(t => [t.sender, t.receiver]).filter(o => o.track === selector);
      if (!isTrack(selector)) return Promise.reject(new TypeError("Failed to execute 'getStats' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStreamTrack'."));
      if (o.length !== 1) return Promise.reject(domErr('InvalidAccessError', "Failed to execute 'getStats' on 'RTCPeerConnection': " + (o.length ? 'There is more than one sender or receiver for the track.' : 'There is no sender or receiver for the track.')));
      return o[0].getStats();
    }
    const request = ++k.requests;
    return new Promise(resolve => { k.stats.set(request, resolve); R.stats(k.id, request); });
  }
  addTrack(track, ...list) {
    const k = this[KEY], what = "Failed to execute 'addTrack' on 'RTCPeerConnection': ";
    if (!arguments.length) throw new TypeError(what + '1 argument required, but only 0 present.');
    if (!isTrack(track)) throw new TypeError(what + "parameter 1 is not of type 'MediaStreamTrack'.");
    if (!list.every(isStream)) throw new TypeError(what + "parameter 2 is not of type 'MediaStream'.");
    if (k.closed) throw closedError('addTrack');
    list = [...new Set(list)];
    if (k.transceivers.some(t => t.sender.track === track)) throw domErr('InvalidAccessError', what + 'A sender already exists for the track.');
    let t = k.transceivers.find(t => { const s = t[KEY]; return s.kind === track.kind && !s.stopped && s.sender.track === null && !s.sent; });
    if (t) {
      const id = k.id, tid = t[KEY].tid, d = t.direction;
      setTrack(t.sender, track);
      t.sender[KEY].streams = list;
      R.setStreams(id, tid, list.map(s => s.id));
      R.setDirection(id, tid, d === 'recvonly' || d === 'sendrecv' ? 'sendrecv' : 'sendonly');
    } else t = addTransceiver(this, track.kind, { track, list, byTrack: true });
    negotiation(this);
    return t.sender;
  }
  removeTrack(sender) {
    const k = this[KEY], what = "Failed to execute 'removeTrack' on 'RTCPeerConnection': ";
    if (!arguments.length) throw new TypeError(what + '1 argument required, but only 0 present.');
    if (!(sender instanceof RTCRtpSender)) throw new TypeError(what + "parameter 1 is not of type 'RTCRtpSender'.");
    if (k.closed) throw closedError('removeTrack');
    const t = k.transceivers.find(t => t.sender === sender);
    if (!t) { if (sender[KEY].pc !== this) throw domErr('InvalidAccessError', what + 'The sender was not created by this peer connection.'); return; }
    if (sender.track === null) return;
    setTrack(sender, null);
    const d = t.direction;
    if (d === 'sendrecv') t.direction = 'recvonly'; else if (d === 'sendonly') t.direction = 'inactive';
  }
  addTransceiver(from, init) {
    const k = this[KEY], what = "Failed to execute 'addTransceiver' on 'RTCPeerConnection': ";
    if (!arguments.length) throw new TypeError(what + '1 argument required, but only 0 present.');
    const track = from !== null && typeof from === 'object' && isTrack(from) ? from : null, kind = track ? track.kind : String(from);
    if (kind !== 'audio' && kind !== 'video') throw new TypeError(what + "The argument provided as parameter 1 is not a valid MediaStreamTrack kind ('audio' or 'video').");
    const d = dictionary(init, what.slice(0, -2), 'RTCRtpTransceiverInit');
    const direction = enumOf(what.slice(0, -2), d, 'direction', ['RTCRtpTransceiverInit', 'RTCRtpTransceiverDirection'], DIRECTIONS, 'sendrecv');
    if (direction === 'stopped') throw new TypeError(what + "Cannot create a transceiver with direction 'stopped'.");
    const list = d.streams === undefined ? [] : [...new Set(d.streams)];
    if (!list.every(isStream)) throw new TypeError(what + "Failed to read the 'streams' property from 'RTCRtpTransceiverInit': Failed to convert value to 'MediaStream'.");
    let encodings = (d.sendEncodings === undefined ? [] : [...d.sendEncodings]).map(e => readEncoding(e, what));
    if (encodings.length > 1) {
      const rids = encodings.map(e => e.rid);
      if (rids.some((r, i) => r === undefined || !/^[a-zA-Z0-9]{1,16}$/.test(r) || rids.indexOf(r) !== i)) throw new TypeError(what + 'Invalid RID value provided.');
      // Sound has no layers; of pictures Chrome sends three at most.
      encodings = encodings.slice(0, kind === 'audio' ? 1 : 3);
      const n = encodings.length;
      if (encodings.every(e => e.scaleResolutionDownBy === undefined)) encodings.forEach((e, i) => { e.scaleResolutionDownBy = 2 ** (n - 1 - i); });
    }
    if (encodings.length === 1) delete encodings[0].rid;
    if (!encodings.length) encodings = [{ active: true }];
    if (k.closed) throw closedError('addTransceiver');
    const t = addTransceiver(this, kind, { direction, track, list, encodings });
    negotiation(this);
    return t;
  }
  getTransceivers() { return [...this[KEY].transceivers]; }
  getSenders() { return this[KEY].transceivers.filter(t => !t[KEY].stopped).map(t => t.sender); }
  getReceivers() { return this[KEY].transceivers.filter(t => !t[KEY].stopped).map(t => t.receiver); }
  addStream(stream) {
    if (!isStream(stream)) throw new TypeError("Failed to execute 'addStream' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStream'.");
    if (isClosed(this)) throw closedError('addStream');
    for (const t of stream.getTracks()) if (!this.getSenders().some(s => s.track === t)) this.addTrack(t, stream);
  }
  removeStream(stream) {
    if (!isStream(stream)) throw new TypeError("Failed to execute 'removeStream' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStream'.");
    if (isClosed(this)) throw closedError('removeStream');
    for (const s of this.getSenders()) if (s.track && stream.getTracks().includes(s.track)) this.removeTrack(s);
  }
  getLocalStreams() { return [...new Set(this.getSenders().filter(s => s.track).flatMap(s => s[KEY].streams))]; }
  getRemoteStreams() { return [...this[KEY].remote.values()]; }
  close() {
    const k = this[KEY];
    if (k.closed) return;
    k.last = [0, 1, 2, 3].map(which => R.description(k.id, which));
    k.closed = true;
    k.ice = k.connection = 'closed';
    k.dtls[KEY].state = 'closed';
    k.dtls[KEY].ice[KEY].state = 'closed';
    if (k.sctp) k.sctp[KEY].state = 'closed';
    const channels = [...k.channels.values()];
    for (const c of channels) c[KEY].stream = c.id;
    for (const t of k.transceivers) { t[KEY].stopped = true; t[KEY].sender[KEY].track = null; }
    dropped.unregister(k);
    connections.delete(k.id);
    active.delete(this);
    R.release(k.id);
    k.id = 0;
    for (const resolve of k.stats.values()) resolve(new RTCStatsReport(TOKEN, []));
    if (channels.length) task(() => { for (const c of channels) channelClosed(c); });
  }
}
const pick = (pc, pending, current) => describe(pc, pending) || describe(pc, current);
getters(RTCPeerConnection.prototype, {
  localDescription() { return pick(this, 1, 0); },
  currentLocalDescription() { return describe(this, 0); },
  pendingLocalDescription() { return describe(this, 1); },
  remoteDescription() { return pick(this, 3, 2); },
  currentRemoteDescription() { return describe(this, 2); },
  pendingRemoteDescription() { return describe(this, 3); },
  signalingState() { const k = this[KEY]; return k.closed ? 'closed' : R.signaling(k.id); },
  iceGatheringState() { return this[KEY].gathering; },
  iceConnectionState() { return this[KEY].ice; },
  connectionState() { return this[KEY].connection; },
  canTrickleIceCandidates() { const k = this[KEY]; return k.closed ? null : R.canTrickle(k.id) ?? null; },
  sctp() { return this[KEY].sctp; },
});
handler(RTCPeerConnection, 'negotiationneeded', 'icecandidate', 'signalingstatechange', 'iceconnectionstatechange', 'connectionstatechange', 'icegatheringstatechange', 'icecandidateerror', 'track', 'datachannel', 'addstream', 'removestream');
defineProps(RTCPeerConnection, { generateCertificate(algorithm) { return generateCertificate(algorithm); } });
for (const [m, n] of [['createOffer', 0], ['createAnswer', 0], ['setLocalDescription', 0], ['setRemoteDescription', 1], ['addIceCandidate', 0], ['getStats', 0], ['createDataChannel', 1], ['addTrack', 1], ['addTransceiver', 1], ['removeTrack', 1], ['setConfiguration', 0]]) Object.defineProperty(RTCPeerConnection.prototype[m], 'length', { value: n });
Object.defineProperty(RTCPeerConnection, 'length', { value: 0 });

// Events of the engine's thread.
const on = {
  gathering(pc, k, state) {
    const t = k.dtls[KEY].ice;
    if (k.gathering === state) return;
    k.gathering = t[KEY].gathering = state;
    fire(t, new Event('gatheringstatechange'));
    fire(pc, new Event('icegatheringstatechange'));
    if (state === 'complete') fire(pc, new RTCPeerConnectionIceEvent('icecandidate', { [KEY]: 1, candidate: null }));
  },
  candidate(pc, k, candidate, sdpMid, sdpMLineIndex, usernameFragment, url, relay) {
    const c = engineCandidate({ candidate, sdpMid, sdpMLineIndex, usernameFragment }, { url, relay });
    k.dtls[KEY].ice[KEY].locals.push(c);
    fire(pc, new RTCPeerConnectionIceEvent('icecandidate', { candidate: c }));
  },
  candidateerror(pc, k, url, errorCode, errorText) {
    fire(pc, new RTCPeerConnectionIceErrorEvent('icecandidateerror', { url, errorCode, errorText }));
  },
  ice(pc, k, state) {
    k.ice = state;
    const t = k.dtls[KEY].ice;
    t[KEY].state = state;
    fire(t, new Event('statechange'));
    fire(pc, new Event('iceconnectionstatechange'));
  },
  selected(pc, k, local, remote) {
    const t = k.dtls[KEY].ice, make = candidate => new RTCIceCandidate({ candidate, sdpMid: '', sdpMLineIndex: 0 });
    t[KEY].pair = { local: make(local), remote: make(remote) };
    fire(t, new Event('selectedcandidatepairchange'));
  },
  connection(pc, k, state) { k.connection = state; fire(pc, new Event('connectionstatechange')); },
  dtls(pc, k, state, der) {
    const t = k.dtls;
    t[KEY].state = state;
    if (der.byteLength) t[KEY].certificates = [der];
    if (state === 'failed') fire(t, new RTCErrorEvent('error', { error: new RTCError({ errorDetail: 'dtls-failure' }) }));
    fire(t, new Event('statechange'));
  },
  sctp(pc, k, state) { if (k.sctp) { k.sctp[KEY].state = state; fire(k.sctp, new Event('statechange')); } },
  incoming(pc, k, id, label, protocol, ordered, lifetime, retransmits) {
    const channel = new RTCDataChannel(TOKEN, pc, id, { label, protocol, ordered, lifetime: lifetime ?? null, retransmits: retransmits ?? null, negotiated: false });
    // Open before the page sees it, announced after (W3C §6.1.2).
    channel[KEY].state = 'open';
    channel[KEY].announce = true;
    fire(pc, new RTCDataChannelEvent('datachannel', { channel }));
  },
  open(pc, k, id) {
    const c = k.channels.get(id);
    if (!c || c[KEY].state !== 'connecting' && !c[KEY].announce) return;
    c[KEY].announce = false;
    c[KEY].state = 'open';
    fire(c, new Event('open'));
  },
  message(pc, k, id, data) {
    const c = k.channels.get(id);
    if (!c || c[KEY].state !== 'open') return;
    if (typeof data !== 'string' && c[KEY].binaryType === 'blob') data = new I.ours.Blob([data]);
    fire(c, new MessageEvent('message', { data, origin: '' }));
  },
  sent(pc, k, id, bytes) {
    const c = k.channels.get(id);
    if (!c) return;
    const s = c[KEY], before = s.buffered;
    s.buffered = Math.max(0, before - bytes);
    if (before > s.low && s.buffered <= s.low) fire(c, new Event('bufferedamountlow'));
  },
  closing(pc, k, id) {
    const c = k.channels.get(id);
    if (!c || c[KEY].state !== 'open') return;
    c[KEY].state = 'closing';
    fire(c, new Event('closing'));
  },
  closed(pc, k, id, why) { const c = k.channels.get(id); if (c) channelClosed(c, why); },
  stats(pc, k, request, rows) { const f = k.stats.get(request); k.stats.delete(request); if (f) f(new RTCStatsReport(TOKEN, rows)); },
};
I.rtcEvent = (id, kind, ...args) => {
  const pc = connection(id);
  if (pc) on[kind](pc, pc[KEY], ...args);
};
tag(RTCRtpSender, RTCRtpReceiver, RTCRtpTransceiver, RTCSessionDescription, RTCIceCandidate, RTCError, RTCCertificate, RTCStatsReport, RTCIceTransport, RTCDtlsTransport, RTCSctpTransport, RTCDataChannel, RTCPeerConnection);
({
  RTCPeerConnection, webkitRTCPeerConnection: RTCPeerConnection, RTCSessionDescription, RTCIceCandidate, RTCDataChannel, RTCDataChannelEvent,
  RTCPeerConnectionIceEvent, RTCPeerConnectionIceErrorEvent, RTCCertificate, RTCStatsReport, RTCSctpTransport, RTCDtlsTransport, RTCIceTransport,
  RTCError, RTCErrorEvent, RTCRtpSender, RTCRtpReceiver, RTCRtpTransceiver, RTCTrackEvent, MediaStreamEvent,
});
}
