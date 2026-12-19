#!/usr/bin/env python3
import re, json, sys, pathlib, random
root=pathlib.Path(sys.argv[1]); items=[]
for p in sorted(root.glob('crates/*/src/**/*.rs')):
    lines=p.read_text(errors='ignore').split('\n')
    i=0
    while i<len(lines):
        if lines[i].strip().startswith('///'):
            j=i; doc=[]
            while j<len(lines) and lines[j].strip().startswith('///'): doc.append(lines[j].strip()[3:].strip()); j+=1
            while j<len(lines) and lines[j].strip().startswith('#['): j+=1
            if j<len(lines) and re.match(r'\s*(pub(\([^)]*\))? )?(async )?fn ', lines[j]):
                ind=len(lines[j])-len(lines[j].lstrip()); k=j+1
                while k<len(lines) and not (lines[k].startswith(' '*ind+'}') and len(lines[k])-len(lines[k].lstrip())==ind): k+=1
                body='\n'.join(lines[j:k+1])
                first=doc[0] if doc else ''
                if 25<len(first)<140 and 3<k-j<60:
                    items.append({'path':str(p.relative_to(root)),'doc':first,'code':f"// {p.relative_to(root)}\n"+body})
            i=j
        else: i+=1
random.seed(7); random.shuffle(items)
json.dump(items[:1500],open(sys.argv[2],'w'))
print(len(items))
for n,it in enumerate(items[:40]): print(n, it['doc'])
