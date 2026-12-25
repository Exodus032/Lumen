// What names of elements are on the window; named_access.txt holds what Chromium
// gives for `out`.
const out = [];
const show = r => r && r.nodeType ? '<' + r.localName + (r.id ? ' ' + r.id : '') + '>' : r instanceof HTMLCollection ? 'collection ' + r.length : typeof r === 'function' ? 'function' : String(r);
const ev = c => { let r; try { r = show((0, eval)(c)); } catch (e) { r = e.name + ': ' + e.message; } out.push(c + ' => ' + r); };
window.make = (tag, attrs) => { const e = document.createElement(tag); for (const k in attrs) e.setAttribute(k, attrs[k]); return document.body.appendChild(e); };
make('div', { id: 'za' }); make('img', { name: 'zi' }); make('form', { name: 'zf' }); make('a', { name: 'zn' }); make('div', { name: 'zd' });
make('div', { id: 'zdup' }); make('p', { id: 'zdup' }); for (const id of ['location', 'toString', 'addEventListener', 'Math', 'name', 'fetch', 'zc', '5', 'a-b', 'zfn', 'zcls', 'constructor']) make('div', { id });
for (const k of ['za', 'zi', 'zf', 'zn', 'zd', 'zdup', 'toString', 'addEventListener', 'Math', 'name', 'fetch', 'constructor']) { ev('typeof ' + k); if (!/Math|constructor/.test(k)) ev(k); }
["'za' in window", "'zn' in window", "window.hasOwnProperty('za')", "Object.keys(window).includes('za')", "Reflect.ownKeys(window).includes('za')", "{let r=false;for(const k in window)if(k==='za')r=true;r}",
"document.getElementById('za').remove();'za' in window", 'za', 'typeof za', 'window.za',
"document.getElementsByName('zi')[0].name='zj';'zi' in window", 'zj', 'zi', "zj.id='zk';zk", "zj", "zk.removeAttribute('name');typeof zj",
"{const d=document.createElement('div');d.id='late';window.late1=d;'late' in window}", "document.body.append(late1);late", "'use strict';late=6;late", "delete window.late;late", "delete window.late",
"'use strict';late+=6", "late=7;late", "Object.keys(window).includes('late')", "delete window.late;late",
"Object.getOwnPropertyDescriptor(window,'late')", "JSON.stringify(Object.keys(Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Window.prototype),'late')))",
"Object.getOwnPropertyNames(Object.getPrototypeOf(Window.prototype)).length", "Reflect.deleteProperty(Object.getPrototypeOf(Window.prototype),'late')", "window['5']", "5 in window", "window['a-b']",
"var zv1;zv1", "var zc;zc", "let zdup=1;zdup", "window.zdup", "function zfn(){};typeof zfn", "class zcls{};typeof zcls", "typeof window.zcls",
"zdup2=1;make('i',{id:'zdup2'});zdup2", "make('i',{id:'zafter'});zafter", "zafter.id='zafter2';typeof zafter", "zafter2", "zundefined", "'use strict';zundefined=1", "window.zundefined", "'' in window",
"make('div',{id:'ztree'}).innerHTML='<b id=zinner></b>';zinner", "ztree.textContent='';typeof zinner", "with({late:3})late"].forEach(ev);
