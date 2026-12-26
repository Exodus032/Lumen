// Served as /resources/testdriver-vendor.js: what tests ask of the user goes
// into a list that `run.py` works off with real input.
(() => {
  const I = window.test_driver_internal;
  let root = window;
  try { while (root.parent !== root && root.parent.document) root = root.parent; } catch (e) {}
  const td = root.__td ||= {
    list: [], open: new Map(), n: 0,
    take() { return JSON.stringify(this.list.splice(0)); },
    done(id, error) {
      const [ok, no] = this.open.get(id);
      this.open.delete(id);
      error ? no(new Error(error)) : ok();
    },
  };
  const ask = steps => new Promise((ok, no) => { td.open.set(++td.n, [ok, no]); td.list.push([td.n, steps]); });
  // A point of a window in the outermost one.
  const outside = (win, x, y) => {
    try {
      for (; win.parent !== win; win = win.parent) {
        const f = win.frameElement, r = f.getBoundingClientRect();
        x += r.left + f.clientLeft; y += r.top + f.clientTop;
      }
    } catch (e) {}
    return [x, y];
  };
  const middle = (el, dx = 0, dy = 0) => {
    const r = el.getClientRects()[0] || el.getBoundingClientRect(), view = el.ownerDocument.defaultView;
    const l = Math.max(0, r.left), t = Math.max(0, r.top);
    const x = (l + Math.min(view.innerWidth, r.right)) / 2, y = (t + Math.min(view.innerHeight, r.bottom)) / 2;
    return outside(view, Math.floor(x) + dx, Math.floor(y) + dy);
  };
  const NAMES = {'\uE003': 'Backspace', '\uE004': 'Tab', '\uE006': 'Enter', '\uE007': 'Enter', '\uE008': 'Shift', '\uE009': 'Ctrl',
    '\uE00A': 'Alt', '\uE00C': 'Escape', '\uE00D': 'Space', '\uE00E': 'PageUp', '\uE00F': 'PageDown', '\uE010': 'End', '\uE011': 'Home',
    '\uE012': 'ArrowLeft', '\uE013': 'ArrowUp', '\uE014': 'ArrowRight', '\uE015': 'ArrowDown', '\uE017': 'Delete', '\uE03D': 'Meta',
    '\uE050': 'Shift', '\uE051': 'Ctrl', '\uE052': 'Alt', '\uE053': 'Meta', ' ': 'Space', '\n': 'Enter', '\r': 'Enter', '\t': 'Tab'};
  const name = k => NAMES[k] || (k >= '\uE000' && k <= '\uE05D' ? null : k);
  const refuse = what => Promise.reject(new Error(`not supported here: ${what}`));

  I.in_automation = true;
  I.click = el => { const [x, y] = middle(el); return ask([['move', x, y], ['down', x, y, 0], ['up', x, y, 0]]); };
  I.send_keys = (el, keys) => {
    if (el.localName === 'input' && el.type === 'file') return refuse('files');
    if (el.ownerDocument.activeElement !== el) el.focus();
    const list = [...keys].map(name);
    return list.includes(null) ? refuse('key') : ask([...list.flatMap(k => [['keydown', k], ['keyup', k]]), ['release']]);
  };
  I.action_sequence = (sources, context) => {
    const steps = [], at = {};
    const ticks = Math.max(0, ...sources.map(s => s.actions.length));
    for (const s of sources) {
      if (s.type === 'pointer' && s.parameters && s.parameters.pointerType && s.parameters.pointerType !== 'mouse') return refuse(s.parameters.pointerType);
    }
    for (let i = 0; i < ticks; i++) {
      let pause = 0;
      for (const s of sources) {
        const a = s.actions[i];
        if (!a) continue;
        const p = at[s.id] ||= [0, 0];
        const point = () => {
          if (a.origin && a.origin.getBoundingClientRect) return middle(a.origin, a.x, a.y);
          if (a.origin === 'pointer') return [p[0] + a.x, p[1] + a.y];
          return outside(context || window, a.x, a.y);
        };
        switch (a.type) {
          case 'pointerMove': at[s.id] = point(); steps.push(['move', ...at[s.id]]); break;
          case 'pointerDown': steps.push(['down', ...p, a.button || 0]); break;
          case 'pointerUp': steps.push(['up', ...p, a.button || 0]); break;
          case 'keyDown': case 'keyUp': {
            const k = name(a.value);
            if (!k) return refuse('key');
            steps.push([a.type.toLowerCase(), k]);
            break;
          }
          case 'scroll': steps.push(['wheel', ...point(), a.deltaX, a.deltaY]); break;
          case 'pause': break;
          default: return refuse(a.type);
        }
        pause = Math.max(pause, a.type === 'pause' ? a.duration || 0 : 0);
      }
      if (pause) steps.push(['pause', pause]);
    }
    steps.push(['release']);
    return ask(steps);
  };
})();
