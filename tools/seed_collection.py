"""Replace the local collection with a realistic, larger one (~1500 unique cards).

Usage: python3 seed_collection.py <data dir>
Picks real paper printings from scrollrack.sqlite and writes user.sqlite.
"""
import json
import os
import random
import sqlite3
import sys
import time
import uuid

DATA = sys.argv[1]
TARGET_UNIQUE = 1500
rng = random.Random(20261225)

cat = sqlite3.connect(os.path.join(DATA, "scrollrack.sqlite"))
cat.row_factory = sqlite3.Row
user = sqlite3.connect(os.path.join(DATA, "user.sqlite"))

PAPER = """digital = 0 AND lang = 'en' AND oversized = 0 AND oracle_id IS NOT NULL
  AND set_type NOT IN ('token','memorabilia','funny','minigame','archenemy','planechase')
  AND layout NOT IN ('token','double_faced_token','emblem','art_series','planar','scheme','vanguard')"""

COLS = "id, oracle_id, name, set_code, rarity, released_at, usd, usd_foil, finishes, type_line, edhrec_rank"

# slot key (card_id, finish, condition, lang) -> [oracle_id, qty, created_ms]
slots = {}
oracles = set()

NOW_MS = int(time.time() * 1000)
DAY = 86_400_000


def created_at():
    # Collection built up over ~3 years, more recent additions more likely.
    return NOW_MS - int((rng.random() ** 1.6) * 3 * 365 * DAY)


def pick_finish(card, foil_rate=0.08):
    f = json.loads(card["finishes"])
    if "nonfoil" not in f:
        return f[0]
    if "foil" in f and rng.random() < foil_rate:
        return "foil"
    return "nonfoil"


def pick_condition(card):
    old = card["released_at"] < "2012-01-01"
    r = rng.random()
    if old:
        table = [(0.45, "nm"), (0.75, "lp"), (0.90, "mp"), (0.97, "hp"), (1.0, "dmg")]
    else:
        table = [(0.82, "nm"), (0.94, "lp"), (0.98, "mp"), (0.995, "hp"), (1.0, "dmg")]
    return next(c for p, c in table if r < p)


def pick_lang():
    r = rng.random()
    if r < 0.95:
        return "en"
    return rng.choice(["ja", "ja", "de", "fr", "it", "es", "pt", "zhs", "ko", "ru"])


def add(card, qty, finish=None, condition=None, lang=None, split=True):
    """Add qty copies; with split, copies may spread over conditions/finishes."""
    if qty <= 0:
        return
    oracles.add(card["oracle_id"])
    chunks = [qty]
    if split and qty >= 3 and rng.random() < 0.25:
        k = rng.randint(1, qty - 1)
        chunks = [qty - k, k]
    for n in chunks:
        key = (
            card["id"],
            finish or pick_finish(card),
            condition or pick_condition(card),
            lang or pick_lang(),
        )
        if key in slots:
            slots[key][1] += n
        else:
            slots[key] = [card["oracle_id"], n, created_at()]


def q(sql, *args):
    return cat.execute(sql, args).fetchall()


def printings(oracle_id, priced=False):
    extra = " AND usd IS NOT NULL" if priced else ""
    return q(f"SELECT {COLS} FROM cards WHERE oracle_id = ? AND {PAPER}{extra}", oracle_id)


def one_printing(oracle_id, prefer_cheap=True):
    rows = printings(oracle_id, priced=True) or printings(oracle_id)
    if not rows:
        return None
    if prefer_cheap and rng.random() < 0.7:
        rows = sorted(rows, key=lambda r: r["usd"] if r["usd"] is not None else 1e9)[: max(1, len(rows) // 3)]
    return rng.choice(rows)


# ---------------------------------------------------------------- decks
# Own most deck cards so the buildable/deck views have something real to show,
# but leave a few short so not every deck is complete.
deck_rows = user.execute(
    """SELECT c.card_id, c.oracle_id, sum(c.quantity), max(c.finish)
       FROM deck_cards c JOIN decks d ON d.id = c.deck_id
       WHERE c.deleted_at IS NULL AND d.deleted_at IS NULL
       GROUP BY c.card_id"""
).fetchall()
for card_id, oracle_id, qty, finish in deck_rows:
    rows = q(f"SELECT {COLS} FROM cards WHERE id = ?", card_id)
    if not rows:
        continue
    card = rows[0]
    if "Basic" in (card["type_line"] or ""):
        continue  # basics come from the land box below
    r = rng.random()
    if r < 0.08:
        continue  # missing entirely
    if r < 0.18 and qty > 1:
        qty -= rng.randint(1, qty - 1)  # short a copy or two
    f = finish if finish in json.loads(card["finishes"]) else None
    add(card, qty, finish=f)
print("after decks", len(oracles))

# ---------------------------------------------------------------- basics
# A big land box: many printings, lots of copies, mostly nonfoil NM.
for name in ["Plains", "Island", "Swamp", "Mountain", "Forest"]:
    rows = q(f"SELECT {COLS} FROM cards WHERE name = ? AND {PAPER} AND released_at > '2015-01-01'", name)
    for card in rng.sample(rows, 9):
        add(card, rng.choice([4, 6, 8, 10, 12, 15, 20, 25, 30, 40]), condition="nm", lang="en")
    # a few full-art / foil showpieces
    fancy = [r for r in rows if "foil" in json.loads(r["finishes"])]
    for card in rng.sample(fancy, 3):
        add(card, rng.randint(1, 5), finish="foil", condition="nm", lang="en", split=False)
    # some old beat-up ones
    old = q(f"SELECT {COLS} FROM cards WHERE name = ? AND {PAPER} AND released_at < '2005-01-01'", name)
    for card in rng.sample(old, 2):
        add(card, rng.randint(3, 12), lang="en")
for name in ["Wastes", "Snow-Covered Plains", "Snow-Covered Island", "Snow-Covered Swamp",
             "Snow-Covered Mountain", "Snow-Covered Forest"]:
    rows = q(f"SELECT {COLS} FROM cards WHERE name = ? AND {PAPER}", name)
    for card in rng.sample(rows, min(2, len(rows))):
        add(card, rng.randint(2, 10), lang="en")
print("after basics", len(oracles))

# ---------------------------------------------------------------- nonbasic lands
land_oracles = [r[0] for r in q(
    f"""SELECT oracle_id FROM cards WHERE {PAPER} AND type_line LIKE '%Land%'
        AND type_line NOT LIKE 'Basic%' AND edhrec_rank IS NOT NULL
        GROUP BY oracle_id ORDER BY min(edhrec_rank) LIMIT 450""")]
chosen = rng.sample(land_oracles[:150], 90) + rng.sample(land_oracles[150:], 80)
for oid in chosen:
    card = one_printing(oid)
    if not card:
        continue
    price = card["usd"] or 0
    if price > 40:
        qty = 1
    elif "Gate" in card["type_line"] or price < 0.5:
        qty = rng.choice([1, 2, 3, 4, 5, 6, 8])
    else:
        qty = rng.choice([1, 1, 1, 2, 2, 3, 4])
    add(card, qty)
    if rng.random() < 0.12:  # a second printing of the same land
        other = one_printing(oid)
        if other and other["id"] != card["id"]:
            add(other, rng.randint(1, 2))
print("after lands", len(oracles))

# ---------------------------------------------------------------- expensive staples
def staples(lo, hi, n, pool):
    rows = q(
        f"""SELECT oracle_id FROM cards WHERE {PAPER} AND rarity IN ('rare','mythic','uncommon')
            AND type_line NOT LIKE '%Land%' AND edhrec_rank IS NOT NULL
            GROUP BY oracle_id HAVING min(usd) BETWEEN ? AND ?
            ORDER BY min(edhrec_rank) LIMIT ?""", lo, hi, pool)
    return [r[0] for r in rng.sample(rows, min(n, len(rows)))]

CHASE = ["Ragavan, Nimble Pilferer", "The One Ring", "Sheoldred, the Apocalypse", "Force of Will",
         "Gaea's Cradle", "Mox Diamond", "Jeweled Lotus", "Underground Sea", "Grim Monolith",
         "Orcish Bowmasters", "Fierce Guardianship", "Doubling Season", "Demonic Tutor",
         "Rhystic Study", "Scalding Tarn", "Wrenn and Six", "Teferi's Protection", "Mana Vault",
         "Chrome Mox", "Ancient Tomb", "The Tabernacle at Pendrell Vale", "Imperial Seal",
         "Mox Opal", "Urza's Saga", "Cavern of Souls", "Smothering Tithe"]
for name in rng.sample(CHASE, 14):          # a few chase cards
    rows = q(f"SELECT oracle_id FROM cards WHERE name = ? AND {PAPER} LIMIT 1", name)
    card = rows and one_printing(rows[0][0])
    if card:
        add(card, 1 if (card["usd"] or 0) > 60 else rng.randint(1, 2), split=False)
for oid in staples(20, 100, 45, 250):        # real staples
    card = one_printing(oid)
    if card:
        add(card, rng.choice([1, 1, 1, 1, 2, 2, 3, 4]))
for oid in staples(3, 20, 160, 900):         # solid playables
    card = one_printing(oid)
    if card:
        add(card, rng.choice([1, 1, 1, 2, 2, 3, 4]))
print("after staples", len(oracles))

# ---------------------------------------------------------------- opened boosters
# Bulk from sets that were actually cracked: lots of commons in multiples.
HEAVY = ["blb", "dsk", "fdn", "dft", "tdm", "eoe"]
LIGHT = ["mkm", "woe", "neo", "dmu", "eld", "war", "lci", "otj"]


def open_set(code, share):
    rows = q(f"SELECT {COLS} FROM cards WHERE set_code = ? AND booster = 1 AND {PAPER} "
             "AND type_line NOT LIKE 'Basic%'", code)
    by_rarity = {}
    for r in rows:
        by_rarity.setdefault(r["rarity"], []).append(r)
    plan = {"common": (share, lambda: rng.choice([1, 1, 2, 2, 3, 3, 4, 4, 5, 6, 7, 8, 9, 11])),
            "uncommon": (share * 0.6, lambda: rng.choice([1, 1, 1, 2, 2, 3, 4])),
            "rare": (share * 0.28, lambda: rng.choice([1, 1, 1, 1, 2])),
            "mythic": (share * 0.12, lambda: 1)}
    for rarity, (frac, qty) in plan.items():
        pool = by_rarity.get(rarity, [])
        for card in rng.sample(pool, int(len(pool) * frac)):
            add(card, qty(), finish=pick_finish(card, 0.06), lang="en")


for code in HEAVY:
    open_set(code, 0.5)
for code in LIGHT:
    open_set(code, 0.18)
print("after boosters", len(oracles))

# ---------------------------------------------------------------- old bulk / trades
# Fill to the target with cheap cards from all over Magic's history, the kind
# that turns up in a trade binder or a bulk lot.
filler = [r[0] for r in q(
    f"""SELECT oracle_id FROM cards WHERE {PAPER} AND type_line NOT LIKE '%Land%'
        AND edhrec_rank IS NOT NULL GROUP BY oracle_id HAVING min(usd) < 3
        ORDER BY min(edhrec_rank) LIMIT 6000""")]
rng.shuffle(filler)
for oid in filler:
    if len(oracles) >= TARGET_UNIQUE:
        break
    if oid in oracles:
        continue
    card = one_printing(oid, prefer_cheap=False)
    if card:
        add(card, rng.choice([1, 1, 1, 1, 2, 2, 3, 4]))
print("final unique", len(oracles))

# ---------------------------------------------------------------- write
def uuid7(ms):
    rand_a = rng.getrandbits(12)
    rand_b = rng.getrandbits(62)
    n = (ms << 80) | (0x7 << 76) | (rand_a << 64) | (0b10 << 62) | rand_b
    return str(uuid.UUID(int=n))


with user:
    user.execute("DELETE FROM collection_cards")
    user.executemany(
        """INSERT INTO collection_cards (id, card_id, oracle_id, finish, condition, lang,
                                         quantity, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)""",
        [
            (uuid7(ts),
             cid, oid, fin, cond, lang, n, ts, ts)
            for (cid, fin, cond, lang), (oid, n, ts) in slots.items()
        ],
    )
print("rows", len(slots), "copies", sum(v[1] for v in slots.values()))
