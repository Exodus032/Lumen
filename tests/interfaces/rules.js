// CSSOM rule classes and nested rules.
'use strict';
function run() {
  const sheet = text => { const s = document.createElement('style'); s.textContent = text; document.head.append(s); return s.sheet; };
  const show = r => [r.constructor.name, r.type, Object.prototype.toString.call(r), r.cssText];
  const all = (name, text) => t(name, () => [...sheet(text).cssRules].map(show));
  all('nested', '.a { color: red; &:hover { color: blue } .b & { top: 1px } > c { left: 2px } b { right: 3px } margin: 0; @media print { color: green; i { color: black } } --x: {a:b}; padding: 1px }');
  t('nested rules', () => { const r = sheet('.a { color: red; &:hover { color: blue } margin: 0; @media print { color: green; i { color: black } } }').cssRules[0]; return [r.cssRules.length, [...r.cssRules].map(show), r.style.length, r.cssRules[0].parentRule === r, r.cssRules[0].parentStyleSheet === r.parentStyleSheet, [...r.cssRules[2].cssRules].map(show), r.cssRules[0].selectorText]; });
  t('nested insert', () => { const r = sheet('.a { color: red }').cssRules[0]; const i = r.insertRule('& b { top: 1px }'); r.insertRule('i { left: 1px }', 1); r.style.margin = '1px'; const a = r.cssText; r.deleteRule(0); r.cssRules[0].style.left = '5px'; return [i, a, r.cssText, r.cssRules.length]; });
  t('nested errors', () => sheet('.a{}').cssRules[0].insertRule('b { }', 3));
  t('nested errors 2', () => sheet('.a{}').cssRules[0].deleteRule(0));
  t('nested applies', () => {
    const w = document.getElementById('work');
    w.innerHTML = '<p class="nst"><b>x</b></p>';
    const r = sheet('.nst { color: rgb(1, 2, 3); b { color: rgb(4, 5, 6) } }').cssRules[0], c = e => getComputedStyle(w.querySelector(e)).color;
    const a = [c('p'), c('b')];
    r.cssRules[0].style.color = 'rgb(7, 8, 9)';
    a.push(c('b'));
    r.deleteRule(0);
    a.push(c('b'));
    return a;
  });
  all('starting style', '@starting-style { a { opacity: 0 } } a { @starting-style { opacity: 0 } }');
  all('counter style', '@counter-style th { system: cyclic; symbols: "a" "b"; suffix: " "; }');
  t('counter style fields', () => { const r = sheet('@counter-style th { system: cyclic; symbols: "a" "b"; suffix: " "; }').cssRules[0]; return [r.name, r.system, r.symbols, r.suffix, r.prefix, r.additiveSymbols, r.negative, r.range, r.pad, r.speakAs, r.fallback]; });
  all('font palette', '@font-palette-values --p { font-family: Bixa; base-palette: 3; override-colors: 0 red; }');
  t('font palette fields', () => { const r = sheet('@font-palette-values --p { font-family: Bixa; base-palette: 3; override-colors: 0 red; }').cssRules[0]; return [r.name, r.fontFamily, r.basePalette, r.overrideColors]; });
  all('view transition', '@view-transition { navigation: auto; types: a b; }');
  t('view transition fields', () => { const r = sheet('@view-transition { navigation: auto; types: a b; }').cssRules[0]; return [r.navigation, r.types, Object.isFrozen(r.types)]; });
  all('position try', '@position-try --t { top: 1px; margin: 2px }');
  t('position try fields', () => { const r = sheet('@position-try --t { top: 1px; margin: 2px }').cssRules[0]; return [r.name, r.style.top, r.style.length, Object.prototype.toString.call(r.style)]; });
  all('namespace', '@namespace svg url(http://www.w3.org/2000/svg); @namespace "http://x";');
  t('namespace fields', () => [...sheet('@namespace svg url(http://www.w3.org/2000/svg); @namespace "http://x";').cssRules].map(r => [r.prefix, r.namespaceURI]));
  all('layer', '@layer a, b; @layer a { p { top: 0 } } @layer { p { top: 0 } }');
  t('import', () => { const r = sheet('@import url("data:text/css,") layer(x) supports(display: grid) screen;').cssRules[0]; return [r.layerName, r.supportsText, r.media.mediaText]; });
  t('import plain', () => { const r = sheet('@import "data:text/css,";').cssRules[0]; return [r.layerName, r.supportsText, r.media.mediaText]; });
  t('container', () => { const r = sheet('@container box (min-width: 1px) { p { top: 0 } }').cssRules[0]; return [r.containerName, r.containerQuery, r.conditionText, r.type]; });
  t('constants', () => Object.keys(CSSRule).map(k => [k, CSSRule[k], CSSRule.prototype[k]]).sort());
  t('group', () => { const r = sheet('@media (min-width: 1px) { a { top: 0 } }').cssRules[0]; r.insertRule('b { left: 0 }', 1); return [r.cssText, r.conditionText, r.media.mediaText]; });
}
