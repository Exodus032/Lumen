// IndexedDB: records in bulk, with options and directions.
'use strict';
async function run() {
  const db = await new Promise((done, fail) => {
    const q = indexedDB.open('records' + Math.random(), 1);
    q.onupgradeneeded = () => {
      const o = q.result.createObjectStore('o', { keyPath: 'k' });
      o.createIndex('i', 'v', { multiEntry: true });
      for (let k = 1; k < 5; k++) o.add({ k, v: [k % 2, 'x'] });
    };
    q.onsuccess = () => done(q.result);
    q.onerror = () => fail(q.error);
  });
  const store = () => db.transaction('o').objectStore('o'), index = () => store().index('i');
  const list = a => a.map(r => (r instanceof IDBRecord ? [r.key, r.primaryKey, r.value] : r));
  const at = async (label, fn) => {
    let v;
    try { const q = fn(); v = list(await new Promise((r, j) => { q.onsuccess = () => r(q.result); q.onerror = () => j(q.error); })); } catch (e) { v = failure(e); }
    t(label, () => v);
  };
  await at('all', () => store().getAllRecords());
  await at('options', () => store().getAllRecords({ query: IDBKeyRange.lowerBound(2), count: 2, direction: 'prev' }));
  await at('one key', () => store().getAllRecords({ query: 3 }));
  await at('index', () => index().getAllRecords({ count: 3 }));
  for (const direction of ['nextunique', 'prev', 'prevunique']) await at(`index ${direction}`, () => index().getAllRecords({ direction }));
  await at('values backwards', () => store().getAll({ direction: 'prev', count: 2 }));
  await at('keys backwards', () => index().getAllKeys({ direction: 'prev' }));
  await at('count 0', () => store().getAllKeys(null, 0));
  await at('count', () => store().getAllKeys(undefined, 2));
  await at('wrong direction', () => store().getAllRecords({ direction: 'zz' }));
  await at('wrong count', () => store().getAllRecords({ count: -1 }));
  await at('no options', () => store().getAllRecords(1));
  await at('negative', () => store().getAll(undefined, -1));
  t('IDBRecord', () => [Object.getOwnPropertyNames(IDBRecord.prototype), Object.prototype.toString.call(Object.create(IDBRecord.prototype))]);
  t('new IDBRecord', () => new IDBRecord());
  db.close();
}
