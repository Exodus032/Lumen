// Collects what a case observed: `log()` calls and every violation.
window.lines = [];
window.log = s => { lines.push(String(s)); };
window.violation = e => {
  const at = e.target === document ? 'document' : e.target === window ? 'window' : e.target.localName ? `<${e.target.localName}${e.target.id ? '#' + e.target.id : ''}>` : String(e.target);
  const cut = u => u.split(location.origin).join('{own}');
  return ['violation', e.effectiveDirective, e.violatedDirective, cut(e.blockedURI), e.disposition, JSON.stringify(e.sample), cut(e.sourceFile), e.statusCode, 'at ' + at, cut(e.originalPolicy)].join(' | ');
};
document.addEventListener('securitypolicyviolation', e => log(violation(e)));
window.addEventListener('message', e => { if (typeof e.data === 'string') log('message ' + e.data); });
window.color = id => log(`color ${id} ${getComputedStyle(document.getElementById(id)).color}`);
window.attempt = (name, f) => { try { log(`${name}: ${f()}`); } catch (e) { log(`${name} threw ${e.name}: ${e.message}`); } };
window.watch = (el, name) => { el.onload = () => log(name + ' load'); el.onerror = () => log(name + ' error'); return el; };
