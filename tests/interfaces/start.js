// Publishes what `run` recorded; a table stuck on a promise still reports.
// (A table that navigates starts after `load`, and holds nothing.)
{
  const loaded = window.AFTER_LOAD && document.readyState !== 'complete' ? new Promise(r => addEventListener('load', () => setTimeout(r, 50))) : null;
  const stuck = new Promise(r => setTimeout(r, 20000, 'no'));
  Promise.race([Promise.resolve(loaded).then(run).then(() => 'yes', failure), stuck]).then(end => {
    results.push(['table finished', end]);
    const bytes = new TextEncoder().encode(JSON.stringify(results));
    let hex = '';
    for (const b of bytes) hex += b.toString(16).padStart(2, '0');
    document.documentElement.setAttribute('data-result', hex);
    fetch('/done', { method: 'POST', body: hex });
  });
}
