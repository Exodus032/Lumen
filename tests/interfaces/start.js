// Publishes what `run` recorded; a table stuck on a promise still reports.
{
  const stuck = new Promise(r => setTimeout(r, 15000, 'no'));
  Promise.race([Promise.resolve().then(run).then(() => 'yes', failure), stuck]).then(end => {
    results.push(['table finished', end]);
    const bytes = new TextEncoder().encode(JSON.stringify(results));
    let hex = '';
    for (const b of bytes) hex += b.toString(16).padStart(2, '0');
    document.documentElement.setAttribute('data-result', hex);
    fetch('/done');
  });
}
