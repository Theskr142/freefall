# judge.py FILE WANT : what the saved letter looks like now
import re,sys
import xml.etree.ElementTree as ET
N={"o":"urn:oasis:names:tc:opendocument:xmlns:office:1.0","t":"urn:oasis:names:tc:opendocument:xmlns:text:1.0","s":"urn:oasis:names:tc:opendocument:xmlns:style:1.0","f":"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"}
q=lambda p,n:"{%s}%s"%(N[p],n)
root=ET.parse(sys.argv[1]).getroot(); looks={}
for st in root.iter(q("s","style")):
    tp=st.find("s:text-properties",N); looks[st.get(q("s","name"))]=(tp.get(q("f","font-size")) if tp is not None else None, tp.get(q("f","font-weight")) if tp is not None else None, st.get(q("s","parent-style-name")))
paras=[]
for p in list(root.find("o:body/o:text",N)):
    if p.tag not in (q("t","p"),q("t","h")): continue
    names=[p.get(q("t","style-name"))]+[x.get(q("t","style-name")) for x in p.iter(q("t","span"))]
    known=[looks.get(n,(None,None,None)) for n in names]
    paras.append(("".join(p.itertext()),next((k[0] for k in reversed(known) if k[0]),None),next((k[1] for k in reversed(known) if k[1]),None),known[0][2] or names[0]))
texts=[p[0] for p in paras]; want=sys.argv[2]; first=paras[0] if paras else ("",None,None,None)
same=texts==["Shopping list","Milk and bread for the weekend."]
ok=same and {"24":first[1]=="24pt","bold":first[2]=="bold","heading":"Heading" in (first[3] or "")}[want]
print(("RIGHT" if ok else "WRONG")+("" if same else " THE TEXT CHANGED")+" | "+repr(paras))
