// A page that uses the document, the window and the globals of its
// same-origin frames, and theirs that use its.
const say = line => console.log('is ' + line);
var pageVar='pv',order=[];
const add=(id,at,w)=>{const f=document.createElement('iframe');f.id=id;f.name=id;for(const k in at)f.setAttribute(k,at[k]);f.style.cssText='width:300px;height:100px;border:0';document.body.append(f);return f};
const load=f=>new Promise(r=>f.addEventListener('load',r,{once:true}));
(async()=>{
const f=add('fr',{src:'/child'}),s=add('sib',{srcdoc:'<body>sib<script>window.sibling=()=>parent.fr.own+parent.frames.fr.own<\/script>'});
f.addEventListener('load',()=>order.push('frame load'));
await Promise.all([load(f),load(s)]);
const w=f.contentWindow,d=f.contentDocument;
say('order '+order.join());
say('saw '+JSON.stringify(w.saw));
say('window '+[frames[0]===w,frames.fr===w,window.length,t(()=>fr),w.parent===window,w.top===top,w.frameElement===f,w.self===w,w.eval('window===self&&this===window'),d===w.document,d.defaultView===w,d.URL,d.referrer,w.location.href===d.URL,w.origin,w.length,w.deep===w.frames[0],w.deep.parent===w,w.deep.top===top,w.deep.document.body.textContent,w.deep.frameElement.ownerDocument===d]);
say('globals '+[w.own,w.hit(),w.eval('lex'),t(()=>w.lex),t(()=>w.K),w.eval('typeof K'),w.para===d.getElementById('para'),d.frm===d.forms[0],w.Array===Array,w.Object.getPrototypeOf(w.eval('({})'))===w.Object.prototype]);
say('types '+[d instanceof HTMLDocument,d instanceof w.HTMLDocument,w.para instanceof HTMLElement,w.para instanceof w.HTMLParagraphElement,Node.prototype.hasOwnProperty.call(w,'Node')]);
say('style '+[getComputedStyle(w.para).color,w.getComputedStyle(w.para).width,w.para.offsetHeight,JSON.stringify(w.para.getBoundingClientRect()),w.innerWidth,w.innerHeight,d.documentElement.clientWidth,d.styleSheets[0].cssRules[0].cssText.slice(0,2)]);
f.style.width='200px';say('resized '+[w.innerWidth,d.documentElement.clientWidth]);
const h=document.getElementById('host');const n=w.para;h.append(n);say('adopt '+[n.ownerDocument===document,n instanceof w.HTMLParagraphElement,t(()=>w.para),h.contains(n),d.contains(n)]);
const m=document.createElement('i');d.body.append(m);let ev=[];m.addEventListener('click',e=>ev.push(e.view===w,e.target===m,e instanceof w.PointerEvent,e instanceof PointerEvent));m.click();d.addEventListener('zz',e=>ev.push('zz'+(e instanceof Event)));d.dispatchEvent(new Event('zz'));say('events '+ev);
say('contains '+[document.body.contains(d.body),d.head.compareDocumentPosition(document.createElement('b'))&33]);
say('sibling '+s.contentWindow.sibling());
w.addEventListener('message',e=>{say('msg '+[e.data,e.source===window,e.origin,e instanceof w.MessageEvent]);e.source.postMessage('re','*')});addEventListener('message',e=>say('answer '+[e.data,e.source===w]),{once:true});w.postMessage({a:1}.a,location.origin);await new Promise(r=>setTimeout(r,60));
w.localStorage.x='1';say('storage '+[localStorage.x,w.localStorage===localStorage,w.document.cookie===document.cookie,w.history===history,w.performance===performance]);
try{w.eval('null.x')}catch(e){say('err '+[e instanceof TypeError,e instanceof w.TypeError])}
let st=0;w.eval('var c=0;setInterval(()=>c++,5)');d.open();say('open '+[d.URL,w.location.href===location.href,d===w.document,d.readyState,w.own,d.childNodes.length]);d.write('<p>w<script>window.wr=document.URL<\/script>');d.close();say('written '+[w.wr===location.href,d.body.textContent.slice(0,1),d.readyState,f.contentWindow===w]);
// navigations from every side
let L=load(f);w.location.href='/one';await L;say('nav1 '+[w.v,f.contentWindow===w,f.getAttribute('src')]);
L=load(f);w.eval("location.assign('/two')");await L;say('nav2 '+w.v);
L=load(f);frames.fr.location='/one?q';await L;say('nav3 '+[w.v,w.location.search]);
L=load(f);open('/two','fr');await L;say('nav4 '+w.v);
L=load(f);w.location.reload();await L;say('reload '+w.v);
w.location.hash='h';say('hash '+[w.location.hash,w.v]);
f.srcdoc='<u>sd</u>';await load(f);say('srcdoc '+[f.contentDocument.body.innerHTML,w.location.href,f.contentWindow===w,f.contentDocument.baseURI===document.baseURI]);
f.removeAttribute('srcdoc');await load(f);say('unsrcdoc '+[w.v,w.location.pathname]);
const b=add('blob',{src:URL.createObjectURL(new Blob(['<body>blob<script>var bl=origin<\/script>'],{type:'text/html'}))});await load(b);say('blob '+[t(()=>b.contentDocument.body.textContent.slice(0,4)),t(()=>b.contentWindow.bl===origin)]);
const da=add('data',{src:'data:text/html,<body>x'});await load(da);say('data '+[t(()=>da.contentDocument),t(()=>da.contentWindow.document)]);
const sb=add('sb',{src:'/one',sandbox:'allow-scripts'});await load(sb);say('sandboxed '+[t(()=>sb.contentDocument),t(()=>sb.contentWindow.v)]);
const ns=add('ns',{src:'/one',sandbox:'allow-same-origin'});await load(ns);say('noscript '+[t(()=>ns.contentDocument.body.textContent.slice(0,3)),t(()=>ns.contentWindow.v)]);
say('domain '+[t(()=>{document.domain=location.hostname;return document.domain}),t(()=>{document.domain='evil.test'}),t(()=>b.contentDocument.body)]);
console.log('end');
})().catch(e => { say('failed ' + e.stack); console.log('end'); })
