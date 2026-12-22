// Trusted Types; run with an enforcing CSP and (`trusted-open`) without.
function run(){
 const T=trustedTypes, S=x=>Object.prototype.toString.call(x);
 const mk=(n,o)=>{try{return T.createPolicy(n,o)}catch(e){return e}};
 const full={createHTML:(s,...a)=>s.replace(/</g,'&lt;')+a.join(''),createScript:s=>s,createScriptURL:s=>s};
 t('has',()=>['trustedTypes' in window,S(T),T===window.trustedTypes,Object.getOwnPropertyNames(TrustedTypePolicyFactory.prototype).sort(),Object.getOwnPropertyNames(TrustedTypePolicy.prototype).sort(),Object.getOwnPropertyNames(TrustedHTML.prototype).sort(),Object.getOwnPropertyNames(TrustedScript.prototype).sort(),Object.getOwnPropertyNames(TrustedScriptURL.prototype).sort(),Object.getOwnPropertyNames(TrustedHTML).sort()]);
 const p=mk('a',full);
 t('policy',()=>[S(p),p.name,p.createHTML.length,T.createPolicy.length,String(p.createHTML('<b>',1,2)),S(p.createHTML('x')),p.createHTML('<b>').toJSON(),JSON.stringify({x:p.createHTML('q')})]);
 t('dup',()=>S(T.createPolicy('a',{})));
 t('empty policy',()=>T.createPolicy('b',{}).createHTML('x'));
 t('null result',()=>[String(T.createPolicy('b',{createHTML:()=>null}).createHTML('x')),String(T.createPolicy('b',{createHTML:()=>undefined}).createHTML('x')),String(T.createPolicy('b',{createHTML:()=>5}).createHTML('x')),String(T.createPolicy('b',{createScriptURL:()=>null}).createScriptURL('x'))]);
 t('throws',()=>T.createPolicy('b',{createHTML:()=>{throw new RangeError('no')}}).createHTML('x'));
 t('not fn',()=>T.createPolicy('b',{createHTML:5}));
 t('no opts',()=>S(T.createPolicy('b')));
 t('no args',()=>T.createPolicy());
 t('bad name',()=>T.createPolicy('zzz',{}));
 t('bad opts',()=>T.createPolicy('b',5));
 t('no arg html',()=>p.createHTML());
 t('is',()=>[T.isHTML(p.createHTML('x')),T.isHTML('x'),T.isScript(p.createScript('x')),T.isScriptURL(p.createScriptURL('x')),T.isHTML(p.createScript('x')),T.isHTML({__proto__:TrustedHTML.prototype}),T.isHTML(null)]);
 t('empties',()=>[String(T.emptyHTML),String(T.emptyScript),S(T.emptyHTML),S(T.emptyScript),T.emptyHTML===T.emptyHTML]);
 t('ctor',()=>new TrustedHTML());t('ctor2',()=>new TrustedTypePolicy());t('ctor3',()=>new TrustedTypePolicyFactory());
 t('forge str',()=>TrustedHTML.prototype.toString.call({}));
 t('forge2',()=>String({__proto__:TrustedHTML.prototype}));
 t('getAttributeType',()=>[T.getAttributeType('script','src'),T.getAttributeType('SCRIPT','SRC'),T.getAttributeType('iframe','srcdoc'),T.getAttributeType('div','onclick'),T.getAttributeType('div','id'),T.getAttributeType('embed','src'),T.getAttributeType('object','data'),T.getAttributeType('object','codebase'),T.getAttributeType('div','onfoo'),T.getAttributeType('script','href','http://www.w3.org/2000/svg'),T.getAttributeType('script','xlink:href','http://www.w3.org/2000/svg','http://www.w3.org/1999/xlink'),T.getAttributeType('script','href','http://www.w3.org/2000/svg','http://www.w3.org/1999/xlink')]);
 t('getPropertyType',()=>[T.getPropertyType('div','innerHTML'),T.getPropertyType('div','outerHTML'),T.getPropertyType('script','src'),T.getPropertyType('script','text'),T.getPropertyType('script','innerText'),T.getPropertyType('script','textContent'),T.getPropertyType('iframe','srcdoc'),T.getPropertyType('embed','src'),T.getPropertyType('object','data'),T.getPropertyType('div','textContent'),T.getPropertyType('div','onclick'),T.getPropertyType('object','codeBase')]);
 t('default null',()=>T.defaultPolicy);
 t('enforced?',()=>{const d=document.createElement('div');try{d.innerHTML='<i>1</i>';return 'open'}catch(e){return e.name+': '+e.message}});
 // eval
 const s=p.createScript;const E=c=>p.createScript(c);
 t('direct eval reads',()=>{let loc=5;return eval(E('loc+1'))});
 t('direct eval writes',()=>{let loc=5;eval(E('loc=9'));return loc});
 t('direct eval this',()=>(function(){return eval(E('this.q'))}).call({q:3}));
 t('direct strict',()=>(function(){'use strict';eval(E('var zq=1'));return typeof zq})());
 t('direct sloppy var',()=>(function(){eval(E('var zq2=1'));return typeof zq2})());
 t('indirect eval',()=>{let loc=5;return (0,eval)(E('typeof loc'))});
 t('indirect var',()=>{(0,eval)(E('var gq=4'));return globalThis.gq});
 t('eval obj',()=>{const o={};return eval(o)===o});
 t('eval html',()=>{const h=p.createHTML('1');return eval(h)===h});
 t('eval url',()=>{const h=p.createScriptURL('1');return eval(h)===h});
 t('eval forged',()=>{const f={__proto__:TrustedScript.prototype,toString:()=>'1+1'};return eval(f)===f});
 t('eval forged ctor',()=>{const f={constructor:TrustedScript,toString:()=>'1+1',[Symbol.toStringTag]:'TrustedScript'};return eval(f)===f});
 t('eval String obj',()=>{const f=new String('1+1');return eval(f)===f});
 t('eval num',()=>eval(5));t('eval none',()=>eval());
 t('eval proxy',()=>{const f=new Proxy(E('1+1'),{});return eval(f)===f});
 t('eval string',()=>eval('1+1'));
 t('indirect string',()=>(0,eval)('1+1'));
 t('Function string',()=>Function('return 7')());
 t('Function trusted',()=>Function(E('return 7'))());
 t('Function trusted args',()=>Function(E('a'),E('b'),E('return a+b'))(1,2));
 t('Function mixed',()=>Function('a',E('return a'))(1));
 t('new Function none',()=>typeof new Function());
 t('Function empty str',()=>typeof new Function(''));
 t('ctor constructor',()=>(()=>{}).constructor('return 8')());
 t('AsyncFunction',()=>typeof (async()=>{}).constructor('return 8'));
 t('GeneratorFunction',()=>typeof (function*(){}).constructor('yield 8'));
 t('AsyncGen',()=>typeof (async function*(){}).constructor('yield 8'));
 t('Async trusted',()=>typeof (async()=>{}).constructor(E('return 8')));
 t('Function identity',()=>[(()=>{}).constructor===Function,Function.prototype.constructor===Function,(()=>{}) instanceof Function,Function.name,Function.length,Function.toString()]);
 t('Reflect.construct',()=>Reflect.construct(Function,['return 8'])());
 t('Reflect.construct trusted',()=>Reflect.construct(Function,[E('return 8')])());
 t('subclass',()=>{class F extends Function{};return new F(E('return 6'))()});
 // sinks
 const el=n=>document.createElement(n);
 const sinks={
  innerHTML:v=>{const d=el('div');d.innerHTML=v;return d.innerHTML},
  outerHTML:v=>{const d=el('div');d.append(el('p'));d.firstChild.outerHTML=v;return d.innerHTML},
  insertAdjacentHTML:v=>{const d=el('div');d.insertAdjacentHTML('beforeend',v);return d.innerHTML},
  shadow:v=>{const d=el('div').attachShadow({mode:'open'});d.innerHTML=v;return d.innerHTML},
  setHTMLUnsafe:v=>{const d=el('div');d.setHTMLUnsafe(v);return d.innerHTML},
  parseHTMLUnsafe:v=>Document.parseHTMLUnsafe(v).body.innerHTML,
  fragment:v=>{const d=document.createRange().createContextualFragment(v);return d.childNodes.length},
  domparser:v=>new DOMParser().parseFromString(v,'text/html').body.innerHTML,
  domparserXml:v=>new DOMParser().parseFromString(v,'text/xml').documentElement.nodeName,
  srcdoc:v=>{const d=el('iframe');d.srcdoc=v;return d.getAttribute('srcdoc')},
  srcdocAttr:v=>{const d=el('iframe');d.setAttribute('srcdoc',v);return d.getAttribute('srcdoc')},
  execCommand:v=>document.execCommand('insertHTML',false,v),
 };
 for(const k in sinks){t('H str '+k,()=>sinks[k]('<i>1</i>'));t('H tr '+k,()=>sinks[k](T.createPolicy('b',{createHTML:x=>x}).createHTML('<i>1</i>')));t('H wrong '+k,()=>sinks[k](E('<i>1</i>')));}
 const scr={
  text:v=>{const d=el('script');d.text=v;return d.text},
  textContent:v=>{const d=el('script');d.textContent=v;return d.textContent},
  innerText:v=>{const d=el('script');d.innerText=v;return d.textContent},
  svgTextContent:v=>{const d=document.createElementNS('http://www.w3.org/2000/svg','script');d.textContent=v;return d.textContent},
  divTextContent:v=>{const d=el('div');d.textContent=v;return d.textContent},
  onclickAttr:v=>{const d=el('div');d.setAttribute('onclick',v);return d.getAttribute('onclick')},
  onfooAttr:v=>{const d=el('div');d.setAttribute('onfoo',v);return d.getAttribute('onfoo')},
  timeout:v=>typeof setTimeout(v,1e6),interval:v=>typeof setInterval(v,1e6),
 };
 for(const k in scr){t('S str '+k,()=>scr[k]('1;'));t('S tr '+k,()=>scr[k](E('1;')));t('S wrong '+k,()=>scr[k](p.createHTML('1;')));}
 const url={
  scriptSrc:v=>{const d=el('script');d.src=v;return d.getAttribute('src')},
  scriptSrcAttr:v=>{const d=el('script');d.setAttribute('src',v);return d.getAttribute('src')},
  scriptSrcAttrNS:v=>{const d=el('script');d.setAttributeNS(null,'src',v);return d.getAttribute('src')},
  imgSrc:v=>{const d=el('img');d.src=v;return d.getAttribute('src')},
  embedSrc:v=>{const d=el('embed');d.src=v;return d.getAttribute('src')},
  objectData:v=>{const d=el('object');d.data=v;return d.getAttribute('data')},
  svgHref:v=>{const d=document.createElementNS('http://www.w3.org/2000/svg','script');d.setAttribute('href',v);return d.getAttribute('href')},
  worker:v=>S(new Worker(v)),
  attrNode:v=>{const d=el('script');const a=document.createAttribute('src');a.value=v;d.setAttributeNode(a);return d.getAttribute('src')},
  attrValue:v=>{const d=el('script');const a=document.createAttribute('src');d.setAttributeNode(a);a.value=v;return d.getAttribute('src')},
  toggle:v=>{const d=el('script');d.toggleAttribute('src');return d.getAttribute('src')},
 };
 for(const k in url){t('U str '+k,()=>url[k]('/x'));t('U tr '+k,()=>url[k](p.createScriptURL('/x')));t('U wrong '+k,()=>url[k](E('/x')));}
 t('script append text',()=>{const d=el('script');d.append('globalThis.ran=1');document.body.append(d);return globalThis.ran});
 t('script trusted text',()=>{const d=el('script');d.text=E('globalThis.ran2=1');document.body.append(d);return globalThis.ran2});
 t('document.write',()=>{const f=el('iframe');document.body.append(f);const d=f.contentDocument;d.open();d.write('<p>1');d.close();return d.body.innerHTML});
 t('document.write main trusted',()=>typeof document.write(p.createHTML('')));
 t('location js',()=>{location.href='javascript:globalThis.jsq=1';return 1});
 // default policy
 const log=[];
 const d=mk('default',{createHTML:(s,ty,sink)=>{log.push([s,ty,sink]);return s==='no'?null:s+'!'},createScript:(s,ty,sink)=>{log.push([s,ty,sink]);return s==='no'?null:s},createScriptURL:(s,ty,sink)=>{log.push([s,ty,sink]);return s+'?d'}});
 t('default set',()=>[d&&d.name,T.defaultPolicy===d,S(d)]);
 t('second default',()=>T.createPolicy('default',{}));
 for(const k in sinks){t('DH '+k,()=>sinks[k]('<i>1</i>'));}
 t('DH null',()=>sinks.innerHTML('no'));
 for(const k in scr)t('DS '+k,()=>scr[k]('1;'));
 t('DS null',()=>scr.text('no'));
 for(const k in url)if(k!=='worker')t('DU '+k,()=>url[k]('/x'));
 t('D eval',()=>{let l=2;return eval('l+1')});
 t('D ind eval',()=>(0,eval)('1+1'));
 t('D eval no',()=>eval('no'));
 t('D Function',()=>Function('a','b','return a+b')(1,2));
 t('D Async',()=>typeof (async()=>{}).constructor('x','return 8'));
 t('D gen',()=>typeof (function*(){}).constructor('yield 1'));
 t('D Function mixed',()=>Function('a',E('return a'))(3));
 t('D Function trusted',()=>Function(E('a'),E('return a'))(3));
 t('log',()=>log);
}
