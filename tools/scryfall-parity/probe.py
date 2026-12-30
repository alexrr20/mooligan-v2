"""Scryfall probe with on-disk cache. Usage: probe.py [--prints|--extra 'k=v'] QUERY...
Prints total and first names. Never requests a URL twice."""
import sys, json, urllib.parse, urllib.request, time, hashlib, os
HERE = os.path.dirname(os.path.abspath(__file__))
CACHE = os.path.join(HERE, "cache")
COUNT = os.path.join(HERE, "request_count.txt")
LAST = [0.0]
def count():
    try: return int(open(COUNT).read())
    except Exception: return 0
def fetch(url):
    key = hashlib.sha1(url.encode()).hexdigest()
    path = os.path.join(CACHE, key + ".json")
    if os.path.exists(path):
        return json.load(open(path))["body"]
    n = count()
    if n >= 350:
        raise SystemExit("request cap reached")
    while True:
        wait = LAST[0] + 1.3 - time.time()
        if wait > 0: time.sleep(wait)
        req = urllib.request.Request(url, headers={"User-Agent": "scrollrack-dev/0.1", "Accept": "application/json"})
        LAST[0] = time.time()
        n1 = count() + 1
        open(COUNT, "w").write(str(n1))
        try:
            body = urllib.request.urlopen(req, timeout=60).read().decode()
        except urllib.error.HTTPError as e:
            if e.code == 429:
                print("429: waiting 120s", file=sys.stderr, flush=True)
                time.sleep(120)
                continue
            body = e.read().decode()
        break
    json.dump({"url": url, "body": body}, open(path, "w"))
    return body
def search(q, extra=""):
    url = "https://api.scryfall.com/cards/search?q=" + urllib.parse.quote(q) + extra
    d = json.loads(fetch(url), strict=False)
    return d
if __name__ == "__main__":
    args = sys.argv[1:]
    extra = ""
    full = False
    out = []
    i = 0
    while i < len(args):
        a = args[i]
        if a == "--extra": extra = args[i+1]; i += 2; continue
        if a == "--full": full = True; i += 1; continue
        d = search(a, extra)
        if d.get("object") == "list":
            names = [c["name"] + ("" if not full else f" [{c['set']} {c['collector_number']}]") for c in d["data"]]
            print(f"[{a}]{extra} => {d['total_cards']}: {names if full else names[:40]}", flush=True)
        else:
            print(f"[{a}]{extra} => ERR {d.get('details')}", flush=True)
        i += 1
