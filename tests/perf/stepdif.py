"""stepdif.py old.exe old.txt new.exe new.txt: instructions by function."""
import subprocess,sys,collections,re
def rd(exe,f):
    C={};ext=0
    for l in open(f):
        a,n=l.split()
        if a=='ext': ext=int(n)
        else: C[a]=int(n)
    A=list(C); o=subprocess.run(['addr2line','-f','-i','-C','-a','-e',exe],input='\n'.join(A),capture_output=True,text=True).stdout.split('\n')
    P,I=collections.Counter(),collections.Counter(); cur=None;names=[];k=0
    def done():
        if cur: P[names[-1] if names else '?']+=C[cur]; I[names[0] if names else '?']+=C[cur]
    for l in o:
        if l.startswith('0x'): done(); cur=l[2:].strip().lstrip('0');names=[];k=0
        elif l:
            if k%2==0: names.append(re.sub(r'::h[0-9a-f]{16}$','',l.strip()))
            k+=1
    done(); P['<system>']=ext; I['<system>']=ext
    return P,I
a,b=rd(*sys.argv[1:3]),rd(*sys.argv[3:5]); n=int(sys.argv[5]) if len(sys.argv)>5 else 30
for k,t in((0,'physical'),(1,'innermost inline')):
    x,y=a[k],b[k]; X,Y=sum(x.values()),sum(y.values()); print(f'--- {t}: {X} -> {Y} ({100*(Y/X-1):+.1f}%)')
    for q in sorted(set(x)|set(y),key=lambda q:-abs(y[q]-x[q]))[:n]: print(f'{100*(y[q]-x[q])/X:+6.2f}%  {x[q]:9} -> {y[q]:9}  {q[:130]}')
