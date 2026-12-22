// Trusted Types under an enforcing policy: `securitypolicyviolation` events,
// `javascript:` navigation, frames, and the default policy's arguments.
async function run(){
 const T=trustedTypes; const ev=[];
 document.addEventListener('securitypolicyviolation',e=>ev.push([e.type,e.blockedURI,e.violatedDirective,e.effectiveDirective,e.disposition,e.sample,e.originalPolicy,e.target===document,e.bubbles,e.composed,e.statusCode]));
 try{document.createElement('div').innerHTML='x'.repeat(60)}catch(e){}
 try{eval('1+1')}catch(e){}
 try{T.createPolicy('zzz',{})}catch(e){}
 try{Function('a','return a')}catch(e){}
 try{setTimeout('1')}catch(e){}
 globalThis.r1=0; location.href='javascript:globalThis.r1=1;void 0'; await new Promise(r=>setTimeout(r,200));
 const a=document.createElement('a');a.href='javascript:globalThis.r2=1;void 0';document.body.append(a);a.click();await new Promise(r=>setTimeout(r,200));
 results.push(['r',[globalThis.r1,globalThis.r2??null].join()]);
 const f=document.createElement('iframe');document.body.append(f);
 t('frame eval',()=>f.contentWindow.eval('1+1'));
 t('frame eval trusted by parent',()=>f.contentWindow.eval(T.createPolicy('a',{createScript:x=>x}).createScript('typeof top.zz')));
 t('frame policy',()=>{const p=f.contentWindow.trustedTypes.createPolicy('a',{createScript:x=>x,createHTML:x=>x});const h=p.createHTML('<b>');const d=document.createElement('div');d.innerHTML=h;return [h instanceof TrustedHTML,T.isHTML(h),d.innerHTML,eval(p.createScript('2+3'))]});
 t('frame innerHTML',()=>{const d=f.contentDocument.createElement('p');d.innerHTML='<i>';return d.innerHTML});
 t('handler parsed',()=>{const d=document.createElement('div');d.innerHTML=T.createPolicy('a',{createHTML:x=>x}).createHTML('<p onclick="globalThis.hh=1">');d.firstChild.click();return globalThis.hh});
 t('handler attrNS',()=>{const d=document.createElement('div');d.setAttributeNS(null,'onclick','1');});
 t('clone srcdoc',()=>{const d=document.createElement('script');d.setAttribute('src',T.createPolicy('a',{createScriptURL:x=>x}).createScriptURL('/q'));return d.cloneNode().src.slice(-2)});
 t('write 2',()=>{document.write(T.createPolicy('a',{createHTML:x=>x}).createHTML(''),'x')});
 t('writeln',()=>{document.writeln('x')});
 t('text node into script',()=>{const s=document.createElement('script');s.appendChild(document.createTextNode('globalThis.tn=1'));document.body.append(s);return globalThis.tn??null});
 t('template html',()=>{const d=document.createElement('template');d.innerHTML='x'});
 t('null html',()=>{const d=document.createElement('div');d.innerHTML=null;return d.innerHTML});
 t('empty html',()=>{const d=document.createElement('div');d.innerHTML='';return d.innerHTML});
 t('codeBase',()=>{const d=document.createElement('object');d.codeBase='x'});
 t('xlink',()=>{const d=document.createElementNS('http://www.w3.org/2000/svg','script');d.setAttributeNS('http://www.w3.org/1999/xlink','href','x')});
 t('svg baseVal',()=>{const d=document.createElementNS('http://www.w3.org/2000/svg','script');d.href.baseVal='x'});
 await new Promise(r=>setTimeout(r,100));
 T.createPolicy('default',{createScript:(s,ty,sink)=>{ev.push(['D',s,ty,sink]);return s}});
 location.href='javascript:globalThis.r1=2;void 0'; await new Promise(r=>setTimeout(r,200));
 a.click();await new Promise(r=>setTimeout(r,200));
 results.push(['r',[globalThis.r1,globalThis.r2??null].join()]);
 eval('1');(0,eval)('2');new Function('a','b','return a');(async()=>{}).constructor('return 1');(function*(){}).constructor('q','yield 1');
 const s=document.createElement('script');s.append('globalThis.tn2=1');document.body.append(s);
 results.push(['tn2',globalThis.tn2??null]);
 for(const e of ev)results.push(['ev',JSON.stringify(e)]);
}
