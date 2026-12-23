// Element members beyond attribute reflection: detached form state,
// `sheet.disabled`, table editing, SVG lengths.
function run(){
 const mk=(t,a={})=>{const e=document.createElement(t);for(const k in a)e.setAttribute(k,a[k]);return e};
 t('checked attr', ()=>[mk('input',{checked:''}).checked, mk('input',{type:'checkbox',checked:''}).checked, mk('input',{checked:'',type:'checkbox'}).checked]);
 t('selected', ()=>{const o=mk('option',{selected:''});return [o.selected, new Option('a','b',true).selected, new Option('a','b',true,true).selected,new Option('a','b',false,true).selected]});
 t('selected in select', ()=>{const s=mk('select');s.append(mk('option'),mk('option',{selected:''}));return [s.selectedIndex, s.options[1].selected]});
 t('video muted', ()=>{const v=mk('video',{muted:''});return [v.muted,v.defaultMuted, v instanceof HTMLMediaElement]});
 t('innerHTML muted', ()=>{const d=mk('div');d.innerHTML='<video muted>';return d.firstChild.muted});
 t('own desc', ()=>['classList','insertAdjacentHTML','scrollIntoView'].map(k=>typeof Object.getOwnPropertyDescriptor(Element.prototype,k)));
 t('own desc2', ()=>[['HTMLInputElement','value'],['HTMLElement','click'],['HTMLIFrameElement','src'],['Document','adoptNode']].map(([a,k])=>typeof Object.getOwnPropertyDescriptor(globalThis[a].prototype,k)));
}
{const old=run; run=async function(){ old();
 const later=ms=>new Promise(r=>setTimeout(r,ms));
 const st=document.createElement('style'); st.textContent='#main{color:rgb(1,2,3)}'; document.head.append(st);
 const c=()=>getComputedStyle(document.getElementById('main')).color;
 t('style on', c); st.sheet.disabled=true; t('sheet disabled', ()=>[c(), st.disabled, st.hasAttribute('disabled')]); st.disabled=false; t('enabled', c);
 const cs=new CSSStyleSheet({media:'print'}); cs.replaceSync('#main{color:red}'); document.adoptedStyleSheets=[cs]; await later(0); t('constructed media', c);
 const c2=new CSSStyleSheet(); c2.replaceSync('#main{color:rgb(9,9,9)}'); document.adoptedStyleSheets=[c2]; await later(0); t('c2', c); c2.disabled=true; await later(0); t('c2 off', c);
 const w=document.getElementById('work'); w.innerHTML='<table id=t><thead><tr><th>h</table>'; const T=w.firstChild;
 t('table', ()=>{const r=T.insertRow(); r.insertCell().textContent='a'; r.insertCell(0).textContent='b'; const r2=T.insertRow(1); T.createCaption().textContent='cap'; T.createTFoot().insertRow(); const b=T.createTBody(); return [T.outerHTML, r.rowIndex, r2.rowIndex, r.sectionRowIndex, r.cells[1].cellIndex, T.rows.length, T.tBodies.length]});
 t('table del', ()=>{T.deleteRow(0);T.deleteRow(-1);T.deleteTFoot();T.deleteCaption();return T.outerHTML});
 t('table err', ()=>T.insertRow(9)); t('table err2', ()=>T.deleteRow(9)); t('table err3', ()=>T.rows[0].deleteCell(7)); t('row err', ()=>T.rows[0].insertCell(-2));
 t('head', ()=>{const h=T.createTHead(); T.tHead=null; const n=document.createElement('thead'); T.tHead=n; return [T.outerHTML,T.tHead===n]});
 t('tfoot bad', ()=>{T.tFoot=document.createElement('thead')});
 w.innerHTML='<svg viewBox="0 0 100 50" width="200" height="100"><rect id=r x="1em" y="5" width="50%" height="10mm"/><text id=x x="1 2,3" y="4em">hi</text><linearGradient id=g/><marker id=m orient="45deg"/><stop id=s offset="25%"/></svg>'; const by=i=>document.getElementById(i);
 const L=l=>[l.value.toFixed(2),l.unitType,l.valueInSpecifiedUnits,l.valueAsString];
 t('svg lengths', ()=>['x','y','width','height'].map(k=>L(by('r')[k].baseVal)));
 t('svg set', ()=>{const v=by('r').width.baseVal; v.value=25; const a=by('r').getAttribute('width'); v.convertToSpecifiedUnits(5); const b=by('r').getAttribute('width'); v.valueAsString='3cm'; v.newValueSpecifiedUnits(3,2); return [a,b,by('r').getAttribute('width')]});
 t('svg list', ()=>{const l=by('x').x.baseVal; const n=[l.numberOfItems,l[1].value]; const e=by('x').ownerSVGElement.createSVGLength(); e.valueAsString='7px'; l.appendItem(e); l[0].value=9; return [...n,by('x').getAttribute('x'),l.length]});
 t('svg misc', ()=>[by('g').x2.baseVal.valueAsString,by('m').orientType.baseVal,by('m').orientAngle.baseVal.value,by('s').offset.baseVal,by('r').x.baseVal===by('r').x.baseVal, by('r').ownerSVGElement.viewBox.baseVal.width, by('r').ownerSVGElement.preserveAspectRatio.baseVal.align]);
 t('svg default', ()=>{const f=document.createElementNS('http://www.w3.org/2000/svg','filter');return ['x','width'].map(k=>f[k].baseVal.valueAsString)});
 t('hits', ()=>{const s=by('r').ownerSVGElement,q=s.createSVGRect();q.width=100;q.height=100;return [s.getIntersectionList(q,null).length, s.checkIntersection(by('r'),q), s.checkEnclosure(by('r'),q)]});
 w.innerHTML='<label for=me>l</label><meter id=me min=0 max=10 low=2 high=8 value=5></meter><progress id=pr max=4 value=1></progress><form id=fo><output id=o>x</output></form><label>q<progress id=p2></progress></label>';
 t('meter', ()=>[by('me').labels.length, by('pr').position, by('p2').labels.length, by('p2').position]);
 t('output', ()=>{const o=by('o'); o.value='y'; const a=[o.defaultValue,o.value]; o.defaultValue='z'; const b=[o.defaultValue,o.value]; by('fo').reset(); return [...a,...b,o.value,o.defaultValue]});
}}
