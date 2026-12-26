"""asym.py exe stacks [n]: allocations by site in our crates."""
import subprocess,sys,collections,re
exe,f=sys.argv[1:3]; n=int(sys.argv[3]) if len(sys.argv)>3 else 50
L=[l.split() for l in open(f)]
L=[[l[0]]+[x if x=='ext' else format(int(x,16)-1,'x') for x in l[1:]] for l in L]
A=sorted({x for l in L for x in l[1:] if x!='ext'})
o=subprocess.run(['addr2line','-i','-a','-e',exe],input='\n'.join(A),capture_output=True,text=True).stdout.split('\n')
S={};cur=None
for l in o:
    if l.startswith('0x'): cur=l[2:].strip().lstrip('0'); S[cur]=[]
    elif cur and l: S[cur].append(l.strip().replace('\\','/'))
C=collections.Counter();Z=collections.defaultdict(collections.Counter)
for l in L:
    sites=[re.sub(r'.*/crates/','',s).split(' ')[0] for x in l[1:] for s in S.get(x,[]) if '/crates/' in s and '/registry/' not in s and 'examples' not in s]
    dep=[re.sub(r'.*/(registry/src/[^/]*/|third_party/)','',s).split(' ')[0] for x in l[1:] for s in S.get(x,[]) if '/registry/' in s or 'third_party' in s]
    k=(' < '.join(sites[:3]) or '?')+('   via '+dep[0] if dep else '')
    C[k]+=1;Z[k][l[0]]+=1
print(len(L)); [print(f'{c:6} {k}  {dict(Z[k].most_common(4))}') for k,c in C.most_common(n)]
