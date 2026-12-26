"""sym.py exe samples [n]: self and inclusive shares by function."""
import subprocess,sys,collections,re
exe,f=sys.argv[1:3]; n=int(sys.argv[3]) if len(sys.argv)>3 else 45
L=[l.split() for l in open(f) if l.strip()]
# waiting threads: leaf is external and nothing of ours within the first frames
L=[l for l in L if not(l[0]=='ext' and not any(x!='ext' for x in l[1:3]))]
L=[[x if x=='ext' or i==0 else format(int(x,16)-1,'x') for i,x in enumerate(l)] for l in L]
A=sorted({x for l in L for x in l if x!='ext'})
o=subprocess.run(['addr2line','-f','-i','-C','-e',exe]+['-a'],input='\n'.join(A),capture_output=True,text=True).stdout.split('\n')
S={};cur=None
for l in o:
    if l.startswith('0x'): cur=l[2:].lstrip('0'); S[cur]=[]; k=0
    elif cur is not None and l:
        if k%2==0: S[cur].append(re.sub(r'::h[0-9a-f]{16}$','',l))
        k+=1
phys,self_,inc=collections.Counter(),collections.Counter(),collections.Counter()
for l in L:
    names=[s for x in l for s in (S.get(x,['?']) if x!='ext' else ['ext'])]
    self_[names[0]]+=1; phys[(S.get(l[0],['?'])[-1] if l[0]!='ext' else 'ext<'+(S.get(next((x for x in l if x!='ext'),''),['?'])[-1]))]+=1
    for x in set(names): inc[x]+=1
T=len(L); print('samples',T)
print('--- phys'); [print(f'{100*c/T:5.1f}% {k[:150]}') for k,c in phys.most_common(n)]
print('--- self'); [print(f'{100*c/T:5.1f}% {k[:150]}') for k,c in self_.most_common(n)]
print('--- inclusive'); [print(f'{100*c/T:5.1f}% {k[:150]}') for k,c in inc.most_common(n+30)]
