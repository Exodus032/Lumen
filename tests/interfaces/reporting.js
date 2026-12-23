// ReportingObserver on a page whose policy allows no images.
'use strict';
async function run() {
  const later = ms => new Promise(r => setTimeout(r, ms));
  const block = n => { const i = new Image(); i.src = `/blocked${n}.png`; };
  const plain = r => { const o = r.toJSON(); for (const k of ['documentURL', 'blockedURL', 'sourceFile']) o.body[k] = String(o.body[k]).replace(/^http:\/\/[^/]*/, ''); for (const k of ['lineNumber', 'columnNumber']) o.body[k] = typeof o.body[k]; return o.body; };
  block(1);
  await later(200);
  const seen = [], early = [], other = [];
  const o = new ReportingObserver((list, self) => seen.push([list, self]));
  const b = new ReportingObserver(list => early.push(...list), { buffered: true, types: ['csp-violation'] });
  const n = new ReportingObserver(list => other.push(...list), { buffered: true, types: ['deprecation'] });
  o.observe(); b.observe(); n.observe();
  await later(200);
  t('buffered', () => [seen.length, early.length, other.length, plain(early[0])]);
  block(2);
  await later(300);
  t('observed', () => { const [list, self] = seen[0], r = list[0]; return [seen.length, self === o, list.length, r.type, new URL(r.url).pathname, Object.prototype.toString.call(r), Object.prototype.toString.call(r.body), r.body instanceof ReportBody, r.body.blockedURL.endsWith('/blocked2.png'), r.body.disposition]; });
  t('json', () => Object.keys(seen[0][0][0].toJSON()).join());
  o.disconnect();
  block(3);
  await later(300);
  t('disconnected', () => [seen.length, early.length, o.takeRecords().length]);
  t('bad', () => new ReportingObserver());
  t('bad 2', () => new ReportingObserver(5));
  t('illegal', () => [typeof Report, typeof ReportBody, typeof CSPViolationReportBody]);
}
