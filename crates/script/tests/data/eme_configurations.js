(async () => {
  const out = {};
  const t = async (name, f) => { try { const v = await f(); out[name] = typeof v === 'object' && v !== null && v instanceof MediaKeySystemAccess ? JSON.stringify(v.getConfiguration()) : typeof v === 'string' ? v : v === undefined ? 'undefined' : (v && v.constructor ? v.constructor.name + ':' : '') + JSON.stringify(v); } catch (e) { out[name] = 'E ' + e.name + ': ' + e.message; } };
  const R = (ks, c) => navigator.requestMediaKeySystemAccess(ks, c), CK = 'org.w3.clearkey';
  const v = (c, x = {}) => [{ videoCapabilities: [{ contentType: c, ...x }] }];
  const ok = 'video/mp4; codecs="avc1.42E01E"';
  await t('noargs', () => navigator.requestMediaKeySystemAccess());
  await t('onearg', () => navigator.requestMediaKeySystemAccess(CK));
  await t('emptyks', () => R('', [{}]));
  await t('emptycfg', () => R(CK, []));
  await t('cfgnotarray', () => R(CK, 5));
  await t('cfgnum', () => R(CK, [5]));
  await t('nocaps', () => R(CK, [{}]));
  await t('unknown', () => R('com.foo', v(ok)));
  await t('unknown2', () => R('org.w3.clearkey.foo', v(ok)));
  await t('upper', () => R('org.w3.ClearKey', v(ok)));
  await t('nonascii', () => R('org.w3.clearkeyé', v(ok)));
  await t('playready', () => R('com.microsoft.playready.recommendation', v(ok)));
  await t('basic', () => R(CK, v(ok)));
  await t('initTypes', () => R(CK, [{ initDataTypes: ['foo', 'webm', 'cenc', 'keyids'], ...v(ok)[0] }]));
  await t('initTypesBad', () => R(CK, [{ initDataTypes: ['foo'], ...v(ok)[0] }]));
  await t('initTypesEmpty', () => R(CK, [{ initDataTypes: [''], ...v(ok)[0] }]));
  await t('second', () => R(CK, [{ initDataTypes: ['foo'], ...v(ok)[0] }, { label: 'b', ...v(ok)[0] }]));
  await t('distReq', () => R(CK, [{ distinctiveIdentifier: 'required', ...v(ok)[0] }]));
  await t('distNot', () => R(CK, [{ distinctiveIdentifier: 'not-allowed', persistentState: 'not-allowed', ...v(ok)[0] }]));
  await t('persReq', () => R(CK, [{ persistentState: 'required', ...v(ok)[0] }]));
  await t('distBad', () => R(CK, [{ distinctiveIdentifier: 'foo', ...v(ok)[0] }]));
  await t('sessTemp', () => R(CK, [{ sessionTypes: ['temporary'], ...v(ok)[0] }]));
  await t('sessPers', () => R(CK, [{ sessionTypes: ['persistent-license'], ...v(ok)[0] }]));
  await t('sessFoo', () => R(CK, [{ sessionTypes: ['foo'], ...v(ok)[0] }]));
  await t('sessEmpty', () => R(CK, [{ sessionTypes: [], ...v(ok)[0] }]));
  for (const c of ['', 'video/mp4', 'video/webm', 'video/mp4; codecs=""', 'video/mp4;codecs="avc1.42E01E,mp4a.40.2"', 'audio/mp4; codecs="mp4a.40.2"', 'video/mp4; codecs="avc1"', 'video/webm; codecs="vp8"', 'video/webm; codecs="vp9"', 'video/webm; codecs="vp09.00.10.08"', 'video/mp4; codecs="vp09.00.10.08"', 'video/webm; codecs="av01.0.04M.08"', 'video/mp4; codecs="av01.0.04M.08"', 'video/mp4; codecs="hvc1.1.6.L93.B0"', 'video/mp4; codecs="flac"', 'foo/bar; codecs="avc1.42E01E"', 'video/webm; codecs="theora"', 'video/mp4; codecs="avc1.42E01E"; foo=bar', 'video/ogg; codecs="vorbis"', 'VIDEO/MP4; CODECS="avc1.42E01E"', 'application/mp4; codecs="avc1.42E01E"', 'foo'])
    await t('v ' + c, () => R(CK, v(c)));
  for (const c of ['audio/mp4', 'audio/mp4; codecs="mp4a.40.2"', 'audio/webm; codecs="opus"', 'audio/webm; codecs="vorbis"', 'audio/mp4; codecs="opus"', 'audio/mp4; codecs="flac"', 'audio/ogg; codecs="vorbis"', 'video/mp4; codecs="mp4a.40.2"', 'audio/mpeg', 'audio/webm; codecs="opus,vorbis"', 'audio/mp4; codecs="mp4a.40.5"', 'audio/mp4; codecs="ec-3"'])
    await t('a ' + c, () => R(CK, [{ audioCapabilities: [{ contentType: c }] }]));
  await t('robust', () => R(CK, v(ok, { robustness: 'SW' })));
  await t('robustEmpty', () => R(CK, v(ok, { robustness: '' })));
  for (const s of ['cenc', 'cbcs', 'cbcs-1-9', 'cens', 'cbc1', 'foo', '', null, undefined]) await t('scheme ' + s, () => R(CK, v(ok, { encryptionScheme: s })));
  await t('schemeWebm', () => R(CK, v('video/webm; codecs="vp9"', { encryptionScheme: 'cbcs' })));
  await t('mixed', () => R(CK, [{ videoCapabilities: [{ contentType: 'foo/bar' }, { contentType: ok }, { contentType: ok }], audioCapabilities: [{ contentType: 'audio/mp4; codecs="mp4a.40.2"' }] }]));
  await t('badaudio', () => R(CK, [{ videoCapabilities: [{ contentType: ok }], audioCapabilities: [{ contentType: 'audio/foo' }] }]));
  await t('emptyvideo', () => R(CK, [{ videoCapabilities: [], audioCapabilities: [{ contentType: 'audio/mp4; codecs="mp4a.40.2"' }] }]));
  return Object.entries(out).map(([k, v]) => `${k} => ${v}`).join('\n');
})()
