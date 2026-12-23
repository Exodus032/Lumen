// One side of a call between two browsers; see signal.py. `test` is `data`
// or `media`. All media is made here: a canvas and an oscillator.
const q = Object.fromEntries(new URLSearchParams(location.search));
const other = q.role === 'offer' ? 'answer' : 'offer';
const lines = [];
const log = (...a) => { lines.push(a.join(' ')); document.getElementById('log').textContent = lines.join('\n'); };
const send = m => fetch(`/send?room=${q.room}&to=${other}`, { method: 'POST', body: JSON.stringify(m) });
const report = r => fetch(`/result?room=${q.room}&role=${q.role}`, { method: 'POST', body: JSON.stringify(r) });
const sleep = ms => new Promise(r => setTimeout(r, ms));
const until = async (what, f, ms = 60000) => {
  const end = performance.now() + ms;
  for (;;) {
    const v = await f();
    if (v) return v;
    if (performance.now() > end) throw new Error('timeout: ' + what);
    await sleep(50);
  }
};

const pc = new RTCPeerConnection();
let sending = Promise.resolve();
pc.onicecandidate = e => { sending = sending.then(() => send({ candidate: e.candidate })); };
pc.oniceconnectionstatechange = () => log('ice', pc.iceConnectionState);
pc.onconnectionstatechange = () => log('connection', pc.connectionState);
const describe = async () => { await pc.setLocalDescription(); const description = pc.localDescription; sending = sending.then(() => send({ description })); await sending; };
const early = [];
const signalling = async () => {
  for (;;) {
    const m = await (await fetch(`/poll?room=${q.room}&to=${q.role}`)).json();
    if (!m) continue;
    if (m.done) return;
    if (m.description) {
      await pc.setRemoteDescription(m.description);
      if (m.description.type === 'offer') await describe();
      for (const c of early.splice(0)) await pc.addIceCandidate(c);
    } else if (!pc.remoteDescription) early.push(m.candidate);
    else await pc.addIceCandidate(m.candidate);
  }
};
const stats = async type => [...(await pc.getStats()).values()].filter(s => s.type === type);

const hash = async b => [...new Uint8Array(await crypto.subtle.digest('SHA-256', b))].map(x => x.toString(16).padStart(2, '0')).join('');
const dataTest = async () => {
  const got = {}, done = {}, channels = {};
  const run = (c, side) => {
    c.binaryType = 'arraybuffer';
    channels[side] = c;
    got[side] = [];
    c.onmessage = async e => { got[side].push(typeof e.data === 'string' ? e.data.length > 50 ? 'long ' + e.data.length : e.data : `${e.data.byteLength} ${(await hash(e.data)).slice(0, 8)}`); };
    c.onclose = () => log(side, 'closed');
  };
  pc.ondatachannel = e => { log('datachannel', e.channel.label, e.channel.ordered, e.channel.maxRetransmits); run(e.channel, e.channel.label); };
  if (q.role === 'offer') {
    run(pc.createDataChannel('main'), 'main');
    run(pc.createDataChannel('loose', { ordered: false, maxRetransmits: 0 }), 'loose');
    await describe();
  }
  await until('channels', () => channels.main?.readyState === 'open' && channels.loose?.readyState === 'open');
  const big = new Uint8Array(200000).map((_, i) => i * 7);
  const t0 = performance.now();
  channels.main.send('hi from ' + q.role);
  channels.main.send('');
  channels.main.send('ü€😀');
  channels.main.send(big);
  channels.main.send(new ArrayBuffer(0));
  channels.main.send('x'.repeat(100000));
  for (let i = 0; i < 20; i++) channels.loose.send('u' + i);
  await until('messages', () => got.main.length >= 6 && got.loose.length >= 15);
  // Throughput: 20 MB one way.
  const chunk = new Uint8Array(16384);
  let received = 0;
  channels.main.onmessage = e => { if (typeof e.data === 'string') done.end = true; else received += e.data.byteLength; };
  await sleep(300);
  const t1 = performance.now();
  if (q.role === 'offer') {
    for (let i = 0; i < 1280; i++) {
      if (channels.main.bufferedAmount > 1 << 20) await new Promise(r => { channels.main.bufferedAmountLowThreshold = 1 << 18; channels.main.onbufferedamountlow = r; });
      channels.main.send(chunk);
    }
    channels.main.send('end');
    await until('end', () => done.end);
  } else {
    await until('bulk', () => done.end);
    channels.main.send('end');
  }
  const seconds = (performance.now() - t1) / 1000;
  const pair = (await stats('candidate-pair')).find(p => p.nominated && p.state === 'succeeded');
  if (q.role === 'answer') { await sleep(300); channels.main.close(); }
  await until('close', () => channels.main.readyState === 'closed');
  return { main: got.main, loose: got.loose.length, first: Math.round(t1 - t0), received, megabytesPerSecond: +(20.97 / seconds).toFixed(1), pair: !!pair };
};

const mediaTest = async () => {
  const canvas = document.body.appendChild(document.createElement('canvas'));
  canvas.width = 640; canvas.height = 360;
  const g = canvas.getContext('2d');
  const color = q.role === 'offer' ? [200, 40, 40] : [40, 40, 200];
  let n = 0;
  setInterval(() => { g.fillStyle = `rgb(${color})`; g.fillRect(0, 0, 640, 360); g.fillStyle = '#fff'; g.fillRect(n++ * 5 % 600, 150, 40, 60); }, 33);
  const audio = new AudioContext(), tone = audio.createOscillator(), out = audio.createMediaStreamDestination();
  tone.frequency.value = q.role === 'offer' ? 440 : 880;
  tone.connect(out); tone.start();
  // (Sound needs a click in both browsers.)
  addEventListener('mousedown', () => audio.resume());
  const stream = new MediaStream([...canvas.captureStream(30).getVideoTracks(), ...out.stream.getAudioTracks()]);
  const remote = {};
  pc.ontrack = e => { log('track', e.track.kind, e.streams.length, e.transceiver.mid, e.track.muted); remote[e.track.kind] = e; };
  for (const t of stream.getTracks()) pc.addTrack(t, stream);
  if (q.role === 'offer') await describe();
  await until('tracks', () => remote.audio && remote.video);
  const video = document.body.appendChild(document.createElement('video'));
  video.muted = true; video.autoplay = true;
  // (Chrome decodes remote sound only for a media element.)
  video.srcObject = new MediaStream([remote.video.track, remote.audio.track]);
  video.play().catch(e => log('play', e.message));
  await until('picture', () => video.videoWidth > 0);
  const look = document.createElement('canvas');
  look.width = 64; look.height = 36;
  const l = look.getContext('2d', { willReadFrequently: true });
  const pixel = () => { l.drawImage(video, 0, 0, 64, 36); return [...l.getImageData(5, 5, 1, 1).data].slice(0, 3); };
  const want = q.role === 'offer' ? [40, 40, 200] : [200, 40, 40];
  const seen = await until('color', () => { const p = pixel(); return p.every((v, i) => Math.abs(v - want[i]) < 40) && p; });
  const source = audio.createMediaStreamSource(new MediaStream([remote.audio.track])), an = audio.createAnalyser();
  an.fftSize = 4096;
  source.connect(an);
  const bins = new Float32Array(an.frequencyBinCount);
  const wantHz = q.role === 'offer' ? 880 : 440;
  const hz = await until('tone', () => { an.getFloatFrequencyData(bins); let b = 0; bins.forEach((v, i) => { if (v > bins[b]) b = i; }); const f = b * audio.sampleRate / an.fftSize; return Math.abs(f - wantHz) < 30 && Math.round(f); });
  await sleep(6000);
  const inbound = await stats('inbound-rtp'), outbound = await stats('outbound-rtp');
  const pick = (s, keys) => Object.fromEntries(keys.map(k => [k, s[k]]));
  return {
    seen, hz, size: [video.videoWidth, video.videoHeight],
    inbound: inbound.map(s => pick(s, ['kind', 'packetsReceived', 'packetsLost', 'framesDecoded', 'keyFramesDecoded', 'frameWidth', 'concealedSamples', 'totalSamplesReceived', 'pliCount'])),
    outbound: outbound.map(s => pick(s, ['kind', 'packetsSent', 'framesEncoded', 'frameWidth', 'bytesSent', 'nackCount', 'pliCount', 'targetBitrate'])),
  };
};

signalling().catch(e => log('signalling', e.message));
(q.test === 'media' ? mediaTest : dataTest)().then(
  r => report({ ok: true, ...r, log: lines, ua: navigator.userAgent }),
  e => report({ ok: false, error: String(e), log: lines, ua: navigator.userAgent }),
);
