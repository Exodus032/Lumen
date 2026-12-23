// Form-associated custom elements, element internals, custom states, the
// `formdata` event and ARIA element references.
'use strict';
async function run(){
 const later=(ms=0)=>new Promise(r=>setTimeout(r,ms));
 const w=document.getElementById('work'), log=[];
 class F extends HTMLElement { static formAssociated=true; static observedAttributes=['value'];
  constructor(){super(); this.i=this.attachInternals(); log.push('ctor');}
  connectedCallback(){log.push('connected')} disconnectedCallback(){log.push('disconnected')}
  attributeChangedCallback(n,o,v){log.push('attr '+v); this.i.setFormValue(v)}
  formAssociatedCallback(f){log.push('assoc '+(f&&f.id))} formDisabledCallback(d){log.push('disabled '+d)} formResetCallback(){log.push('reset')} }
 w.innerHTML='<form id=fo><fieldset id=fs disabled><x-f id=e name=n value=v></x-f></fieldset><label id=lb for=e>L</label></form><form id=other></form>';
 customElements.define('x-f',F);
 const by=i=>document.getElementById(i), take=()=>log.splice(0).join();
 const e=by('e'), i=e.i;
 t('upgrade',()=>take());
 t('state',()=>[i.form===by('fo'), i.labels.length, i.willValidate, e.matches(':disabled'), e.matches(':enabled'), by('fo').elements.length, [...new FormData(by('fo'))].length]);
 by('fs').disabled=false; t('enable',()=>[take(), i.willValidate, e.matches(':enabled'), JSON.stringify([...new FormData(by('fo'))])]);
 t('valid',()=>[i.validity.valid, i.checkValidity(), e.matches(':valid'), i.validationMessage]);
 let inv=0; e.addEventListener('invalid',v=>{inv++; v.preventDefault()});
 t('invalid',()=>{i.setValidity({customError:true,tooLong:true},'bad'); return [i.validity.valid,i.validity.customError,i.validity.tooLong,i.checkValidity(),by('fo').checkValidity(),i.reportValidity(),inv,e.matches(':invalid'),by('fo').matches(':invalid'),i.validationMessage, Object.prototype.toString.call(i.validity)]});
 t('no message',()=>i.setValidity({customError:true})); t('bad anchor',()=>i.setValidity({customError:true},'x',document.body)); t('clear',()=>{i.setValidity({}); return [i.validity.valid,i.validationMessage]});
 t('formdata value',()=>{const d=new FormData(); d.append('a','1'); d.append('b',new File(['xyz'],'f.txt',{type:'text/plain'})); i.setFormValue(d); return [...new FormData(by('fo'))].map(([k,v])=>[k,typeof v==='string'?v:v.name+v.size+v.type])});
 t('file value',()=>{i.setFormValue(new File(['xyz'],'g')); return [...new FormData(by('fo'))].map(([k,v])=>[k,typeof v==='string'?v:v.name+v.size])}); 
 t('null value',()=>{i.setFormValue(null); return [...new FormData(by('fo'))].length});
 t('reset',()=>{by('fo').reset(); return take()});
 t('form attr',()=>{e.setAttribute('form','other'); const a=take(); e.removeAttribute('form'); return [a,take(),i.form===by('fo')]});
 t('remove',()=>{e.remove(); const a=take(); by('other').append(e); return [a,take()]});
 t('own disabled',()=>{e.setAttribute('disabled',''); return take()});
 t('states',()=>{const s=i.states; s.add('open'); const st=document.createElement('style'); st.textContent='x-f:state(open){color:rgb(1,2,3)} x-f:state(big) {color:red}'; document.head.append(st); const a=[e.matches(':state(open)'),getComputedStyle(e).color]; s.delete('open'); a.push(e.matches(':state(open)'),getComputedStyle(e).color,s.size,Object.prototype.toString.call(s)); s.add('q'); a.push([...s]); return a});
 t('again',()=>e.attachInternals()); t('div',()=>document.createElement('div').attachInternals()); t('unknown',()=>document.createElement('x-none').attachInternals());
 class P extends HTMLElement{constructor(){super();this.i=this.attachInternals()}}; customElements.define('x-p',P);
 const p=new P(); t('plain',()=>p.i.form); t('plain2',()=>p.i.setFormValue('x')); t('plain3',()=>p.i.checkValidity()); t('plain states',()=>{p.i.states.add('a'); return p.matches(':state(a)')});
 t('aria',()=>{p.i.ariaLabel='x'; p.i.role='button'; return [p.i.ariaLabel,p.i.role,p.i.ariaBusy,p.hasAttribute('role'), p.i.ariaLabelledByElements]});
 t('new',()=>{log.length=0; const n=new F(); by('fo').append(n); return take()});
 t('create',()=>{const n=document.createElement('x-f'); const d=document.createElement('form'); d.id='dd'; d.append(n); const a=take(); by('work').append(d); return [a,take()]});
 class D extends HTMLElement{static disabledFeatures=['internals']}; customElements.define('x-d',D); t('disabled feature',()=>new D().attachInternals());
 w.innerHTML='<form id=f2><input name=a value=1></form><div id=q><i id=z1></i><i id=z2></i></div>';
 by('f2').addEventListener('formdata',ev=>{log.push(ev.formData instanceof FormData, ev.bubbles, ev.isTrusted); ev.formData.append('more','2')});
 log.length=0; t('formdata event',()=>[JSON.stringify([...new FormData(by('f2'))]),take()]);
 const q=by('q');
 t('aria refs',()=>{const a=[q.ariaLabelledByElements,q.ariaActiveDescendantElement]; q.setAttribute('aria-labelledby','z2 z1 none'); a.push(q.ariaLabelledByElements.map(x=>x.id).join(), q.ariaLabelledByElements===q.ariaLabelledByElements,Object.isFrozen(q.ariaLabelledByElements)); q.ariaActiveDescendantElement=by('z1'); a.push(q.getAttribute('aria-activedescendant'),q.ariaActiveDescendantElement.id); q.ariaLabelledByElements=[by('z1')]; a.push(q.getAttribute('aria-labelledby'),q.ariaLabelledByElements.length); const o=document.createElement('p'); q.ariaControlsElements=[o]; a.push(q.ariaControlsElements.length); document.body.append(o); a.push(q.ariaControlsElements.length); q.ariaActiveDescendantElement=null; a.push(q.hasAttribute('aria-activedescendant'));o.remove(); return a});
 t('aria bad',()=>{q.ariaLabelledByElements='x'}); t('aria bad2',()=>{q.ariaActiveDescendantElement={}}); t('aria bad3',()=>{q.ariaLabelledByElements=5});
}
