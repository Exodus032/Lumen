(async () => {
  const lines = [], L = (...a) => lines.push(a.join(" "));
  const CK = "org.w3.clearkey", enc = new TextEncoder, dec = new TextDecoder;
  const cfg = [{ initDataTypes: ["cenc", "keyids", "webm"], videoCapabilities: [{ contentType: 'video/mp4; codecs="avc1.42E01E"' }] }];
  const t = async (name, f) => {
    try {
      const v = await f();
      L(name, "=>", v === undefined ? "undefined" : typeof v === "object" ? Object.prototype.toString.call(v) : String(v));
      return v;
    } catch (e) {
      L(name, "=> E", e.name + (e.quota !== undefined ? "(quota)" : ""), e.message);
    }
  };
  const access = await navigator.requestMediaKeySystemAccess(CK, cfg);
  L("keySystem", access.keySystem, access.getConfiguration() === access.getConfiguration());
  const mk = await access.createMediaKeys();
  L("same", mk === await access.createMediaKeys());
  for (const I of ["MediaKeySystemAccess", "MediaKeys", "MediaKeySession", "MediaKeyStatusMap", "MediaKeyMessageEvent", "MediaEncryptedEvent"]) {
    const C = window[I];
    L(I, C.length, Object.getPrototypeOf(C.prototype).constructor.name, Object.getOwnPropertyNames(C.prototype).map((k) => {
      const d = Object.getOwnPropertyDescriptor(C.prototype, k);
      return k + (typeof d.value === "function" ? "()" + d.value.length : d.set ? "[gs]" : d.get ? "[g]" : "=" + d.value);
    }).join(" "), Object.getOwnPropertySymbols(C.prototype).map(String).join());
    try {
      new C;
    } catch (e) {
      L(" new", e.message);
    }
    try {
      new C("x");
      L(" new x ok");
    } catch (e) {
      L(" new x", e.message);
    }
    try {
      new C("x", {});
      L(" new x {} ok");
    } catch (e) {
      L(" new x {}", e.message);
    }
  }
  L("nav length", navigator.requestMediaKeySystemAccess.length, HTMLMediaElement.prototype.setMediaKeys.length);
  await t("cert", () => mk.setServerCertificate(new Uint8Array([1, 2])));
  await t("certEmpty", () => mk.setServerCertificate(new Uint8Array));
  await t("certNone", () => mk.setServerCertificate());
  await t("certBad", () => mk.setServerCertificate(5));
  await t("policy", () => mk.getStatusForPolicy({ minHdcpVersion: "1.0" }));
  await t("policy2.3", () => mk.getStatusForPolicy({ minHdcpVersion: "2.3" }));
  await t("policyEmpty", () => mk.getStatusForPolicy({}));
  await t("policyNone", () => mk.getStatusForPolicy());
  await t("policyBad", () => mk.getStatusForPolicy({ minHdcpVersion: "x" }));
  await t("policyEmptyStr", () => mk.getStatusForPolicy({ minHdcpVersion: "" }));
  await t("createSession foo", () => mk.createSession("foo"));
  await t("createSession pers", () => mk.createSession("persistent-license"));
  const S = () => {
    const s = mk.createSession();
    for (const e of ["message", "keystatuseschange"])
      s.addEventListener(e, (ev) => L("  event", ev.type, ev.constructor.name, ev.isTrusted, ev.bubbles, ev.cancelable, ev.messageType, ev.message && dec.decode(ev.message), "n=" + s.keyStatuses.size));
    s.closed.then((r) => L("  closed", r, "n=" + s.keyStatuses.size));
    return s;
  };
  let s = S();
  L("new", JSON.stringify(s.sessionId), s.expiration, s.keyStatuses.size, s.closed instanceof Promise, s.keyStatuses === s.keyStatuses);
  await t("update before", () => s.update(new Uint8Array([1])));
  await t("remove before", () => s.remove());
  await t("close before", () => s.close());
  await t("gen after close", () => s.generateRequest("keyids", enc.encode('{"kids":["LwVHf8JLtPrv2GUXFW2v_A"]}')));
  await t("close after close", () => s.close());
  s = S();
  const G = (type, d) => {
    const s = S();
    return s.generateRequest(type, d);
  };
  await t("gen none", () => s.generateRequest());
  await t("gen empty type", () => G("", enc.encode("x")));
  await t("gen empty data", () => G("keyids", new Uint8Array));
  await t("gen bad type", () => G("foo", enc.encode("x")));
  await t("gen keyids bad", () => G("keyids", enc.encode("x")));
  await t("gen keyids nokids", () => G("keyids", enc.encode("{}")));
  await t("gen keyids empty", () => G("keyids", enc.encode('{"kids":[]}')));
  await t("gen keyids num", () => G("keyids", enc.encode('{"kids":[5]}')));
  await t("gen keyids b64", () => G("keyids", enc.encode('{"kids":["AQI="]}')));
  await t("gen keyids short", () => G("keyids", enc.encode('{"kids":["AQI"]}')));
  await t("gen keyids nonascii", () => G("keyids", enc.encode('{"kids":["AQI"],"é":1}')));
  await t("gen webm", () => G("webm", enc.encode("0123456789")));
  await t("gen webm long", () => G("webm", new Uint8Array(600)));
  const pssh = (kids, sys = "1077efecc0b24d02ace33c1e52e2fb4b", ver = 1, data = []) => {
    const h = (x) => x.match(/../g).map((v) => parseInt(v, 16));
    const u = (n) => [n >>> 24, n >>> 16 & 255, n >>> 8 & 255, n & 255];
    const b = [ver, 0, 0, 0, ...h(sys), ...ver ? [...u(kids.length), ...kids.flat()] : [], ...u(data.length), ...data];
    return new Uint8Array([...u(b.length + 8), 112, 115, 115, 104, ...b]);
  };
  const K1 = Array.from({ length: 16 }, (_, i) => i), K2 = K1.map((v) => v + 16);
  await t("gen cenc", () => G("cenc", pssh([K1, K2])));
  await t("gen cenc v0", () => G("cenc", pssh([], undefined, 0)));
  await t("gen cenc nokids", () => G("cenc", pssh([])));
  await t("gen cenc other", () => G("cenc", pssh([K1], "edef8ba979d64acea3c827dcd51d21ed")));
  await t("gen cenc two", () => {
    const a = pssh([K1], "edef8ba979d64acea3c827dcd51d21ed", 0, [1, 2]), b = pssh([K2]);
    const c = new Uint8Array(a.length + b.length);
    c.set(a);
    c.set(b, a.length);
    return G("cenc", c);
  });
  await t("gen cenc junk", () => G("cenc", enc.encode("hello world")));
  const kid = "LwVHf8JLtPrv2GUXFW2v_A";
  const p = s.generateRequest("keyids", enc.encode(`{"kids":["${kid}"]}`));
  L("sid sync", JSON.stringify(s.sessionId));
  await t("gen", () => p);
  L("sid", s.sessionId, s.sessionId.length);
  await t("gen twice", () => s.generateRequest("keyids", enc.encode(`{"kids":["${kid}"]}`)));
  const U = (name, j) => t("update " + name, () => s.update(typeof j === "string" ? enc.encode(j) : enc.encode(JSON.stringify(j))));
  await t("update none", () => s.update());
  await t("update empty", () => s.update(new Uint8Array));
  await U("junk", "abc");
  await U("nokeys", {});
  await U("emptykeys", { keys: [] });
  await U("nokty", { keys: [{ kid, k: "69eaa802a6763af9" }] });
  await U("badk", { keys: [{ kty: "oct", kid, k: "AQI=" }] });
  await U("shortk", { keys: [{ kty: "oct", kid, k: "AQI" }] });
  await U("nok", { keys: [{ kty: "oct", kid }] });
  await U("rsa", { keys: [{ kty: "RSA", kid, k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }] });
  await U("type foo", { keys: [{ kty: "oct", kid, k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }], type: "foo" });
  await U("type pers", { keys: [{ kty: "oct", kid, k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }], type: "persistent-license" });
  await U("alg", { keys: [{ kty: "oct", alg: "A128KW", kid, k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }] });
  await U("ok", { keys: [{ kty: "oct", kid, k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }], type: "temporary" });
  const m = s.keyStatuses;
  L("map", m.size, [...m].map(([k, v]) => k.constructor.name + k.byteLength + v).join(), [...m.keys()].length, [...m.values()].join(), m[Symbol.iterator] === m.entries, m.get(new Uint8Array(3)), m.has(new Uint8Array(3)));
  m.forEach((v, k, mm) => L("forEach", v, k.constructor.name, mm === m));
  try {
    m.get();
  } catch (e) {
    L(e.message);
  }
  try {
    m.get(5);
  } catch (e) {
    L(e.message);
  }
  await U("same again", { keys: [{ kty: "oct", kid, k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }] });
  await U("second", { keys: [{ kty: "oct", kid: "AAECAwQFBgcICQoLDA0ODw", k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }, { kty: "oct", kid: "AQI", k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }] });
  L("order", [...m.keys()].map((k) => new Uint8Array(k).join(".")).join(" | "));
  await t("load", () => s.load("abc"));
  await t("load new", () => mk.createSession().load("abc"));
  await t("load empty", () => mk.createSession().load(""));
  L("expiration", s.expiration);
  const s2 = S();
  await s2.generateRequest("webm", enc.encode("ab"));
  await s2.update(enc.encode(JSON.stringify({ keys: [{ kty: "oct", kid: "YWI", k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }] })));
  const rp = s2.remove();
  L("after remove call", s2.keyStatuses.size);
  await t("remove", () => rp);
  L("removed", s2.keyStatuses.size, [...s2.keyStatuses.values()].join(), s2.sessionId);
  await t("update after remove", () => s2.update(enc.encode(JSON.stringify({ keys: [{ kty: "oct", kid: "YWI", k: "aeqoAqZ2Ovl9mCn1QTGQdQ" }] }))));
  const c1 = s.close(), c2 = s.close();
  await t("close", () => c1);
  await t("close2", () => c2);
  await t("close3", () => s.close());
  L("after", s.sessionId, s.keyStatuses.size, s.expiration, await s.closed);
  await t("update closed", () => s.update(new Uint8Array(1)));
  await t("remove closed", () => s.remove());
  await t("gen closed", () => s.generateRequest("webm", new Uint8Array(2)));
  const v = document.getElementById("v");
  L("mediaKeys", v.mediaKeys);
  await t("set none", () => v.setMediaKeys());
  await t("set 5", () => v.setMediaKeys(5));
  await t("set null", () => v.setMediaKeys(null));
  const a = v.setMediaKeys(mk), b = v.setMediaKeys(mk);
  L("sync", v.mediaKeys);
  await t("set a", () => a);
  await t("set b", () => b);
  L(v.mediaKeys === mk);
  const v2 = document.createElement("video");
  await t("second element", () => v2.setMediaKeys(mk));
  const mk2 = await access.createMediaKeys();
  await t("swap", () => v.setMediaKeys(mk2));
  await t("second now", () => v2.setMediaKeys(mk));
  await t("unset", () => v.setMediaKeys(null));
  L(v.mediaKeys);
  await t("capture", () => {
    v2.captureStream();
  });
  const names = (o) => Object.getOwnPropertyNames(o);
  const hm = names(HTMLMediaElement.prototype);
  L("media order", hm.slice(hm.indexOf("sinkId") - 3, hm.indexOf("setMediaKeys") + 2).join(), hm.indexOf("mediaKeys"), hm.length);
  const nn = names(Navigator.prototype);
  L("nav order", nn.slice(nn.indexOf("requestMediaKeySystemAccess") - 3, nn.indexOf("requestMediaKeySystemAccess") + 3).join());
  L("on", ["onencrypted", "onwaitingforkey"].map((k) => [HTMLMediaElement, HTMLElement, Window].map((C) => k in C.prototype)).join(" "), "onencrypted" in window, document.featurePolicy ? document.featurePolicy.allowsFeature("encrypted-media") : "");
  L("cap", JSON.stringify(await navigator.mediaCapabilities.decodingInfo({ type: "media-source", keySystemConfiguration: { keySystem: CK, video: { robustness: "" } }, video: { contentType: 'video/mp4; codecs="avc1.42E01E"', width: 100, height: 100, bitrate: 1000, framerate: 30 } }), (k, x) => x instanceof MediaKeySystemAccess ? x.getConfiguration() : x));
  await t("cap foo", async () => JSON.stringify(await navigator.mediaCapabilities.decodingInfo({ type: "media-source", keySystemConfiguration: { keySystem: "foo" }, video: { contentType: 'video/mp4; codecs="avc1.42E01E"', width: 100, height: 100, bitrate: 1000, framerate: 30 } })));
  await new Promise((r) => setTimeout(r, 50));
  return lines.join(`
`);
})()
