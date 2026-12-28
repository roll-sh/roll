# dp-frames.py <binary> <outputs…>: of each process that ended, what took its last stack.
import sys,subprocess,bisect,re,collections
b=sys.argv[1]
S=sorted((int(x[0],16),x[2]) for x in (l.split(' ',2) for l in subprocess.run(['nm','-C',b],capture_output=True,text=True).stdout.splitlines()) if len(x)==3 and x[0] and x[1] in 'tT')
K=[a for a,_ in S]; me=[a for a,n in S if n=='on_overflow'][0]
seen=collections.OrderedDict()
for f in sys.argv[2:]:
    L=open(f,errors='replace').read().splitlines()
    at=[l for l in L if re.search(r'AT [0-9a-f]+$',l)]
    said=[l for l in L if ' deep: ' in l or '…' in l or 'joins to the' in l or 'of definitions' in l or 'that ' in l]
    if not at: print('NO FRAMES',f,L[-1][:150] if L else ''); continue
    base=int(at[0].split()[-1],16)-me
    fr=[(int(x[1],16)-base,int(x[2],16)) for x in (l.split() for l in L) if len(x)==3 and x[0]=='F']
    # The handler's own frames stand on another stack.
    k=next((i for i in range(1,len(fr)) if abs(fr[i][1]-fr[i-1][1])>1<<20),0); fr=fr[k:]
    use=collections.Counter(); n=collections.Counter(); tot=0; order=[]
    for (ip,cfa),(ip2,cfa2) in zip(fr,fr[1:]):
        took=cfa2-cfa
        if took<0 or took>30<<20: break
        i=bisect.bisect(K,ip2-1)-1; name=re.sub(r'::\{closure#\d+\}','{}',S[i][1]) if i>=0 else '?'
        use[name]+=took; n[name]+=1; tot+=took
        if 'stacker::' in name or 'psm::' in name: break
    top=use.most_common(6); key=tuple(sorted(x for x,_ in top[:3]))
    seen.setdefault(key,[]).append((f,said[-1][:170] if said else '',tot,[(u,n[x],x[:130]) for x,u in top]))
for key,l in seen.items():
    f,said,tot,top=l[0]
    print(f"\n### {len(l)} cases, {tot>>10} KB: {said}")
    for u,c,x in top: print(f"   {u>>10:>6} KB in {c:>4} frames  {x}")
    for x in l[1:6]: print('   also:',x[1][:110])
