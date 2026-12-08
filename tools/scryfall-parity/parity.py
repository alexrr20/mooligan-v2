import sys, os, json, hashlib, urllib.parse, re
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import probe
HERE=os.path.dirname(os.path.abspath(__file__))
def cached(q):
    url = "https://api.scryfall.com/cards/search?q=" + urllib.parse.quote(q)
    return os.path.exists(os.path.join(HERE,'cache',hashlib.sha1(url.encode()).hexdigest()+'.json'))
qs=[l.rstrip('\n') for l in open(os.path.join(HERE,'queries.txt')) if l.strip()]
if sys.argv[1:]==['count']:
    print(sum(not cached(q) for q in qs), 'uncached of', len(qs)); sys.exit()
ours={}
for line in open(os.path.join(HERE,'ours.tsv')):
    q,cnt,ms,rest=line.rstrip('\n').split('\t',3)
    rows=[r.split('|',3) for r in rest.split(';;')] if rest and cnt!='ERR' else []
    ours[q]=(cnt,float(ms),rows,rest if cnt=='ERR' else '')
K=lambda s: re.sub('[^a-z0-9]','',s.lower())
out=[]; picks_ok=picks_n=0
for q in qs:
    d=probe.search(q)
    oc,ms,rows,err=ours.get(q,('?',0,[],''))
    if d.get('object')!='list':
        sf_total=0; data=[]
    else:
        sf_total=d['total_cards']; data=d['data']
    on=len(rows) if oc not in ('ERR','?') else oc
    status='OK' if on==sf_total else 'DIFF'
    detail=''
    if oc=='ERR': detail='ERR '+err
    elif sf_total<=175 or on<=175:
        sfn={c['name'] for c in data}; our={r[3] for r in rows}
        if sf_total<=175:
            a=sorted(sfn-our); b=sorted(our-sfn)
            if a or b: detail=f'sf-only {a[:8]} ours-only {b[:8]}'
    # printing agreement on first page names in common
    ourpick={r[3]:(r[1],r[2]) for r in rows}
    for c in data[:175]:
        if c['name'] in ourpick and 'unique:prints' not in q and 'unique:art' not in q:
            picks_n+=1; picks_ok+= ourpick[c['name']]==(c['set'],c['collector_number'])
    # order agreement on first 30
    sfo=[c['name'] for c in data[:30]]; oo=[r[3] for r in rows[:30]]
    order_ok = sfo==oo
    out.append((q,sf_total,on,status,ms,order_ok,detail))
for q,s,o,st,ms,ok,det in out:
    print(f'{st:4} {q:45.45} sf={s!s:>6} ours={o!s:>6} {ms:6.1f}ms order={"y" if ok else "n"} {det[:300]}')
print('OK', sum(1 for x in out if x[3]=='OK'), 'of', len(out), ' printing agreement', picks_ok, '/', picks_n)
