# judge.py FILE WANT : what the saved sheet holds now. WANT as "A1=3;B2=12", every other cell must be empty.
import sys
import xml.etree.ElementTree as ET
O="{urn:oasis:names:tc:opendocument:xmlns:office:1.0}"; T="{urn:oasis:names:tc:opendocument:xmlns:table:1.0}"; X="{urn:oasis:names:tc:opendocument:xmlns:text:1.0}"
table=ET.parse(sys.argv[1]).getroot().find(f"{O}body/{O}spreadsheet/{T}table"); got={}; y=0
for row in table.iter(T+"table-row"):
    x=0; again=int(row.get(T+"number-rows-repeated","1"))
    for c in row:
        if c.tag not in (T+"table-cell",T+"covered-table-cell"): continue
        n=int(c.get(T+"number-columns-repeated","1")); v=c.get(O+"value"); v="%g"%float(v) if v else "\n".join("".join(p.itertext()) for p in c.findall(X+"p"))
        if v:
            for r in range(min(again,5)):
                for k in range(min(n,5)): got["ABCDEFGHIJKLMNOPQRSTUVWXYZ"[(x+k)%26]+str(y+r+1)]=v
        x+=n
    y+=again
want=dict(p.split("=",1) for p in sys.argv[2].split(";"))
print(("RIGHT" if got==want else "WRONG")+" | "+" ".join(f"{k}={v}" for k,v in got.items()))
