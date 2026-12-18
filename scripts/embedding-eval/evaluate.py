#!/usr/bin/env python3
import sys, json, time, resource, numpy as np
sys.path.insert(0, sys.argv[1]); from emb import Model
kind, mdir, corpus_f, q_f, ncorpus = sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], int(sys.argv[6])
items=json.load(open(corpus_f))[:ncorpus]; qs=json.load(open(q_f))
m=Model(kind, mdir)
t=time.time(); D=m.embed([it['code'] for it in items]); dt=time.time()-t
res={'model':kind,'docs':len(items),'docs_per_sec':round(len(items)/dt,2)}
ids=sorted(int(k) for k in qs)
langs={'en':[items[i]['doc'] for i in ids]}
for l in ['pt','es','zh']: langs[l]=[qs[str(i)][l] for i in ids]
# English: all docs (doc comment first line) as queries
allq=[it['doc'] for it in items]
def score(Q, targets):
    S=Q@D.T; ranks=[int((S[r]>S[r,t]).sum()) for r,t in enumerate(targets)]
    return {'recall@5':round(float(np.mean([r<5 for r in ranks])),3),'mrr':round(float(np.mean([1/(r+1) for r in ranks])),3),
            'pos_cos_mean':round(float(np.mean([S[r,t] for r,t in enumerate(targets)])),3),'all_cos_mean':round(float(S.mean()),3)}
t=time.time(); QA=m.embed(allq, True); qt=(time.time()-t)/len(allq)
res['query_ms']=round(qt*1000,1)
res['en_all']=score(QA, list(range(len(items))))
for l,q in langs.items(): res[l]=score(m.embed(q,True), ids)
res['peak_rss_mb']=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss//1024
print(json.dumps(res))
