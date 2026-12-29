import sys, hashlib
def leb(d,i):
    r=s=0
    while True:
        b=d[i]; i+=1; r|=(b&0x7f)<<s; s+=7
        if not b&0x80: return r,i
def name(d,i):
    n,i=leb(d,i); return d[i:i+n].decode('utf8','replace'),i+n
for path in sys.argv[1:]:
    d=open(path,'rb').read()
    print(f"== {path} {len(d)}B sha256={hashlib.sha256(d).hexdigest()}")
    assert d[:4]==b'\0asm', d[:4]
    i=8
    while i<len(d):
        sec=d[i]; i+=1; size,i=leb(d,i); end=i+size
        if sec==0:
            nm,j=name(d,i); print(f" custom {nm} {size}B", d[j:end][:120] if nm in('target_features','producers') else '')
        elif sec==2:
            n,j=leb(d,i); print(f" imports {n}")
            for _ in range(n):
                mod,j=name(d,j); nm,j=name(d,j); kind=d[j]; j+=1
                if kind==0: t,j=leb(d,j); desc=f"func type{t}"
                elif kind==1: j+=1; fl=d[j]; j+=1; _,j=leb(d,j); desc="table"
                elif kind==2: fl=d[j]; j+=1; mn,j=leb(d,j); desc=f"mem flags={fl} min={mn}"
                elif kind==3: j+=2; desc="global"
                elif kind==4: j+=1; t,j=leb(d,j); desc=f"tag type{t}"
                else: desc=f"kind{kind}"; break
                print(f"   {mod}.{nm} {desc}")
        elif sec==7:
            n,j=leb(d,i); print(f" exports {n}")
            for _ in range(n):
                nm,j=name(d,j); kind=d[j]; j+=1; idx,j=leb(d,j)
                print(f"   {nm} kind{kind} idx{idx}")
        elif sec==3:
            n,j=leb(d,i); print(f" functions {n}")
        elif sec==10:
            n,j=leb(d,i); print(f" code bodies {n}")
        i=end
