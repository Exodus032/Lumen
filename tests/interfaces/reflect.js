// Every accessor of every HTML and SVG element interface: its default, what it
// reads for a few attribute values, and what assigning to it writes.
function run() {
  const shown = v => (v === null || v === undefined || typeof v !== 'object' && typeof v !== 'function' ? show(v) : Object.prototype.toString.call(v));
  const HTML = 'a area audio base blockquote body br button canvas caption col data datalist del details dialog dir div dl embed fieldset form frameset h1 head hr html iframe img input ins label legend li link map marquee menu meta meter object ol optgroup option output p param picture pre progress q script select slot source span style table tbody td template textarea th time title tr track ul video'.split(' ');
  const SVG = 'svg a circle clipPath ellipse filter foreignObject g image line linearGradient marker mask path pattern polygon radialGradient rect script stop style symbol text textPath tspan use view'.split(' ');
  // Depend on layout, loading or the environment; or are compared elsewhere.
  const skip = /^(?:on|offset|client|scroll|natural)|^(?:outerHTML|innerHTML|baseURI|complete|part|viewportElement|ownerSVGElement|sheet|track|contentWindow|contentDocument|error|buffered|played|seekable|textTracks|currentCSSZoom|ownerDocument|isConnected|childNodes|children|attributes|classList|shadowRoot|customElementRegistry|virtualKeyboardPolicy|focusGroup|focusGroupStart|editContext|writingSuggestions|activeViewTransition|outerText|innerText|interestForElement|sandbox|remote|webkitEntries)$/;
  const values = ['', 'abc', '7', '-3', '1.5', 'http://e.com/x'];
  const add = (label, fn) => { let v; try { v = shown(fn()); } catch (e) { v = failure(e); } results.push([label, v]); };
  // (Naming an interface installs its lazily loaded members.)
  const name = P => { void globalThis[P.constructor.name]; void document.createElementNS('http://www.w3.org/2000/svg', 'svg').viewBox; };
  for (const [ns, tags, stop] of [['http://www.w3.org/1999/xhtml', HTML, Element], ['http://www.w3.org/2000/svg', SVG, Element]]) for (const tag of tags) {
    const make = () => document.createElementNS(ns, tag);
    const P = Object.getPrototypeOf(make());
    name(P);
    for (let p = P; p && p !== stop.prototype && p !== HTMLElement.prototype && p !== SVGElement.prototype || p === HTMLElement.prototype && tag === 'span' || p === SVGElement.prototype && tag === 'g'; p = Object.getPrototypeOf(p)) {
      for (const k of Object.getOwnPropertyNames(p)) {
        const d = Object.getOwnPropertyDescriptor(p, k);
        if (!d || !d.get || skip.test(k)) continue;
        const label = `${ns.endsWith('svg') ? 'svg:' : ''}${tag}.${k}`;
        add(label, () => make()[k]);
        const attr = { htmlFor: 'for', httpEquiv: 'http-equiv', acceptCharset: 'accept-charset', className: 'class', defaultValue: 'value', defaultChecked: 'checked', chOff: 'charoff', ch: 'char' }[k] || k.toLowerCase();
        for (const v of values) add(`${label} [${attr}=${JSON.stringify(v)}]`, () => { const e = make(); e.setAttribute(attr, v); return e[k]; });
        if (!d.set) continue;
        for (const v of ['abc', 7, -3, 1.5, true, null]) add(`${label} = ${v}`, () => { const e = make(); e[k] = v; return e.getAttribute(attr) + ' | ' + shown(e[k]); });
      }
    }
  }
}
