"""
DLsite remote-zip Range probe (v3 - follows full redirect chain).

Flow:
  1. Preload SESSION cookies into a jar.
  2. GET api/v3/download?workno=... and FOLLOW every 3xx
     (api -> /home/download/...html -> ... -> download.dlsite.com/...zip),
     accumulating Set-Cookie (incl. CloudFront-*) along the way, Range applied each hop.
  3. Final hop must answer 206. Remember the final zip URL.
  4. Read central directory via Range (tail), fetch smallest entry + inflate.

Usage (PowerShell):
  python range_probe.py RJ01617970 --cookie "__DLsite_SID=...; play_session=...; jwt=..."

Session cookies: devtools > Storage > Cookies > dlsite.com / play.dlsite.com (login ones).
Keep values local; paste back only the verdict.
"""
import struct, zlib, argparse, urllib.request, urllib.error
from urllib.parse import urljoin
from http.cookiejar import CookieJar, Cookie

UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Gecko/20100101 Firefox/130.0"
DL_API = "https://play.dlsite.com/api/v3/download"

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None

def add_cookie(jar, name, value):
    jar.set_cookie(Cookie(0, name, value, None, False,
        ".dlsite.com", True, True, "/", True, True, None, True, None, None, {}, False))

def hdrs():
    return {"User-Agent": UA, "Referer": "https://play.dlsite.com/", "Accept": "*/*"}

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("workno")
    ap.add_argument("--cookie", required=True)
    a = ap.parse_args()

    jar = CookieJar()
    for part in a.cookie.split(";"):
        part = part.strip()
        if "=" in part:
            k, v = part.split("=", 1)
            add_cookie(jar, k.strip(), v.strip())
    opener = urllib.request.build_opener(
        urllib.request.HTTPCookieProcessor(jar), NoRedirect)

    def hop(url, rng=None):
        req = urllib.request.Request(url, headers=hdrs())
        if rng: req.add_header("Range", rng)
        try:
            r = opener.open(req, timeout=60)
            return r.status, r, None
        except urllib.error.HTTPError as e:
            loc = e.headers.get("Location")
            return e.code, e, (urljoin(url, loc) if loc else None)

    print("== follow chain from api/v3/download (Range bytes=0-0) ==")
    url = f"{DL_API}?workno={a.workno}"
    final = None
    for n in range(12):
        code, resp, loc = hop(url, "bytes=0-0")
        host = url.split("/")[2]
        print(f"  hop{n}: {code}  {host}")
        if code in (200, 206):
            final = url
            cr = resp.headers.get("Content-Range")
            ar = resp.headers.get("Accept-Ranges")
            resp.read()
            print(f"  FINAL: status={code} Content-Range={cr} Accept-Ranges={ar}")
            if code != 206 or not cr:
                print("  -> Range NOT honored on final. (HTTP 200 = whole file only)");
                if not cr: return
            total = int(cr.split("/")[1])
            print(f"  total={total} ({total/1e9:.2f} GB)  RANGE WORKS")
            break
        if 300 <= code < 400 and loc:
            try: resp.read()
            except: pass
            url = loc; continue
        body = b""
        try: body = resp.read()[:200]
        except: pass
        print(f"  STOP: status={code} body={body!r}")
        cf = sorted(c.name for c in jar if c.name.startswith("CloudFront"))
        print(f"  CloudFront cookies so far: {cf}")
        return
    else:
        print("  too many redirects"); return

    cf = sorted(c.name for c in jar if c.name.startswith("CloudFront"))
    print(f"  CloudFront cookies minted: {cf}")

    def rng(s, e):
        req = urllib.request.Request(final, headers=hdrs())
        req.add_header("Range", f"bytes={s}-{e}")
        return opener.open(req, timeout=60).read()

    print("\n== remote central directory ==")
    tl = min(65536, total)
    tail = rng(total-tl, total-1)
    ep = tail.rfind(b"PK\x05\x06")
    if ep < 0: print("  no EOCD (zip64?). stop."); return
    cd_size = struct.unpack("<I", tail[ep+12:ep+16])[0]
    cd_off  = struct.unpack("<I", tail[ep+16:ep+20])[0]
    ne      = struct.unpack("<H", tail[ep+10:ep+12])[0]
    print(f"  entries={ne} cd_off={cd_off} cd_size={cd_size}")
    cd = rng(cd_off, cd_off+cd_size-1)
    ents=[]; i=0
    while i+46<=len(cd) and cd[i:i+4]==b"PK\x01\x02":
        flag=struct.unpack("<H",cd[i+8:i+10])[0]; meth=struct.unpack("<H",cd[i+10:i+12])[0]
        cs=struct.unpack("<I",cd[i+20:i+24])[0]; us=struct.unpack("<I",cd[i+24:i+28])[0]
        nl=struct.unpack("<H",cd[i+28:i+30])[0]; el=struct.unpack("<H",cd[i+30:i+32])[0]
        cl=struct.unpack("<H",cd[i+32:i+34])[0]; lho=struct.unpack("<I",cd[i+42:i+46])[0]
        nm=cd[i+46:i+46+nl].decode("utf-8" if flag&0x800 else "cp932","replace")
        ents.append(dict(name=nm,meth=meth,cs=cs,us=us,lho=lho)); i+=46+nl+el+cl
    print(f"  parsed {len(ents)} entries")

    print("\n== fetch smallest file + inflate ==")
    files=[x for x in ents if x["cs"]>0 and not x["name"].endswith("/")]
    t=min(files,key=lambda x:x["cs"])
    print(f"  target: {t['name']} (cs={t['cs']})")
    lh=rng(t["lho"], t["lho"]+29)
    if lh[:4]!=b"PK\x03\x04": print("  bad local header. stop."); return
    nl=struct.unpack("<H",lh[26:28])[0]; el=struct.unpack("<H",lh[28:30])[0]
    ds=t["lho"]+30+nl+el
    comp=rng(ds, ds+t["cs"]-1)
    out = comp if t["meth"]==0 else zlib.decompress(comp,-15)
    ok = len(out)==t["us"]
    print(f"  inflated {len(out)}/{t['us']} -> {'PASS' if ok else 'MISMATCH'}")
    print("\n=== VERDICT ===")
    print(f"  Range 206: YES | remote central-dir: YES | per-file inflate: {'YES' if ok else 'NO'}")
    print("  -> FULL DESIGN VALIDATED on live data." if ok else "  -> investigate.")

if __name__=="__main__":
    main()
