// Served as /resources/testharnessreport.js: `run.py` reads the results.
setup({output: false});
add_completion_callback((tests, status) => {
  const cut = m => m === null || m === undefined ? '' : String(m).slice(0, 300);
  window.__wpt = JSON.stringify({s: status.status, m: cut(status.message),
    t: tests.map(t => [t.name, t.status, t.status ? cut(t.message) : ''])});
});
