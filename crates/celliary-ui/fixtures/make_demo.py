import json
import random
import sys
from pathlib import Path

rng = random.Random(7)
T0 = 1_800_000_000_000
MIN = 60_000
HOUR = 60 * MIN
DAY = 24 * HOUR


def hlc(ms, counter=0):
    return {"wall_ms": int(ms), "counter": counter}


def key():
    alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    return "".join(rng.choice(alphabet) for _ in range(43))


def hexid(n):
    return "".join(rng.choice("0123456789abcdef") for _ in range(n))


CELLS = [
    ("madrid", "Madrid", "eu", "Madrid", 40.4168, -3.7038, "EUR", [
        ("mad-a", "Las Rozas", 40.4929, -3.8737, 4),
        ("mad-b", "Alcobendas", 40.5475, -3.6420, 3),
        ("mad-c", "Getafe", 40.3083, -3.7327, 3),
    ]),
    ("frankfurt", "Frankfurt", "eu", "Frankfurt", 50.1109, 8.6821, "EUR", [
        ("fra-a", "Frankfurt", 50.1109, 8.6821, 3),
        ("fra-b", "Offenbach", 50.0956, 8.7761, 3),
        ("fra-c", "Eschborn", 50.1436, 8.5700, 2),
    ]),
    ("helsinki", "Helsinki", "eu", "Helsinki", 60.1699, 24.9384, "EUR", [
        ("hel-a", "Helsinki", 60.1699, 24.9384, 2),
        ("hel-b", "Espoo", 60.2055, 24.6559, 2),
        ("hel-c", "Vantaa", 60.2934, 25.0378, 2),
    ]),
    ("virginia", "Virginia", "us", "Ashburn", 39.0438, -77.4874, "USD", [
        ("vir-a", "Ashburn", 39.0438, -77.4874, 4),
        ("vir-b", "Sterling", 39.0062, -77.4286, 3),
        ("vir-c", "Reston", 38.9586, -77.3570, 3),
    ]),
    ("sao-paulo", "São Paulo", "latam", "São Paulo", -23.5505, -46.6333, "USD", [
        ("sao-a", "São Paulo", -23.5505, -46.6333, 3),
        ("sao-b", "Barueri", -23.5113, -46.8768, 2),
        ("sao-c", "Jundiaí", -23.1857, -46.8978, 2),
    ]),
    ("singapore", "Singapore", "apac", "Singapore", 1.3521, 103.8198, "USD", [
        ("sin-a", "Jurong", 1.3329, 103.7436, 2),
        ("sin-b", "Tai Seng", 1.3360, 103.8880, 3),
        ("sin-c", "Changi", 1.3644, 103.9915, 2),
    ]),
]

GUARDIANS = {
    "madrid": [("frankfurt", "hot"), ("virginia", "cold")],
    "frankfurt": [("helsinki", "hot"), ("madrid", "cold")],
    "helsinki": [("frankfurt", "hot")],
    "virginia": [("madrid", "hot"), ("sao-paulo", "cold")],
    "sao-paulo": [("virginia", "hot"), ("madrid", "cold")],
    "singapore": [("frankfurt", "cold"), ("virginia", "cold")],
}

RTT = {
    ("madrid", "frankfurt"): 21.4,
    ("madrid", "helsinki"): 58.2,
    ("frankfurt", "helsinki"): 24.6,
    ("madrid", "virginia"): 82.7,
    ("virginia", "sao-paulo"): 118.3,
    ("madrid", "sao-paulo"): 196.5,
    ("frankfurt", "singapore"): 158.9,
    ("frankfurt", "virginia"): 88.1,
}

FACES = [("madrid", "frankfurt"), ("frankfurt", "helsinki"), ("madrid", "virginia"), ("virginia", "sao-paulo"),
         ("frankfurt", "singapore"), ("madrid", "helsinki"), ("madrid", "sao-paulo")]

PRICES = {
    "EUR": {"voter": 9600, "worker": 18900, "entry": 4800, "spare": 9600},
    "USD": {"voter": 11900, "worker": 22900, "entry": 5900, "spare": 11900},
}
SPECS = {
    "voter": (16, 65536, 960),
    "worker": (32, 131072, 1920),
    "entry": (8, 32768, 480),
    "spare": (16, 65536, 960),
}
NO_PRICE = {"sin-b-3", "sao-c-2", "vir-c-3"}
DEAD = {"sao-a-1": 14, "sao-a-2": 14, "sao-a-3": 14, "sao-b-1": 13}

APPS = {
    "production": {
        "messenger": ("2026.12.3", "2026.12.2", {"api": 4, "media": 2, "push": 1},
                      ["madrid", "frankfurt", "virginia", "sao-paulo", "singapore"]),
        "crm": ("1.8.2", "1.8.1", {"web": 2, "worker": 1}, ["madrid", "frankfurt"]),
        "billing": ("3.3.9", "3.3.8", {"api": 2, "ledger": 1}, ["frankfurt", "helsinki"]),
    },
    "staging": {
        "messenger": ("2026.12.4", "2026.12.3", {"api": 1, "media": 1}, ["madrid"]),
        "crm": ("1.9.0-rc1", "1.8.2", {"web": 1}, ["madrid"]),
    },
    "internal": {
        "wiki": ("4.2.0", "4.1.3", {"web": 1}, ["helsinki"]),
    },
}

IMAGES = {
    "messenger": "registry.acme.example/messenger",
    "crm": "registry.acme.example/crm",
    "billing": "registry.acme.example/billing",
    "wiki": "registry.acme.example/wiki",
}


def manifest(level, app, comps, cells, version):
    lines = ["[app]", f'name = "{app}"', f'level = "{level}"', "cells = [" + ", ".join(f'"{c}"' for c in cells) + "]", ""]
    port = 8080
    for name, replicas in comps.items():
        lines += [
            f"[component.{name}]",
            f'image = "{IMAGES[app]}-{name}@sha256:{hexid(16)}"',
            f"ports = {{ http = {port} }}",
            'health = { http = "/readyz", interval = "5s" }',
            "resources = { cpu = 1.0, memory = \"1GiB\" }",
            'drain = "30s"',
            "",
            f"[component.{name}.scale]",
            f"min = {replicas}",
            f"max = {replicas * 3}",
            "cpu_above = 0.75",
            "",
        ]
        port += 1
    if app in ("messenger", "crm", "billing"):
        lines += ["[database.main]", 'kind = "postgresql"', 'size = "50GiB"', ""]
    if app == "messenger":
        lines += ["[bucket.media]", 'kind = "s3"', "", "[cache.sessions]", 'kind = "rivet"', ""]
    if app == "crm":
        lines += ["[queue.events]", 'kind = "iggy"', "replicas = 3", ""]
    return "\n".join(lines).rstrip() + "\n"


cells = {}
sites = {}
servers = {}
order = []
cell_of_site = {}
for ci, (cid, name, zone, city, lat, lon, cur, site_list) in enumerate(CELLS):
    cells[cid] = {
        "id": cid, "name": name, "zone": zone, "city": city, "geo": {"lat": lat, "lon": lon},
        "guardians": [{"cell": g, "mode": m} for g, m in GUARDIANS[cid]],
        "s3": {"kind": "bundled"}, "spare_rule": 0, "quarantined": None,
        "created": hlc(T0 - 120 * DAY + ci * HOUR),
    }
    for si, (sid, sname, slat, slon, count) in enumerate(site_list):
        sites[sid] = {"id": sid, "cell": cid, "name": sname, "city": sname, "geo": {"lat": slat, "lon": slon}}
        cell_of_site[sid] = cid
        for n in range(1, count + 1):
            srv = f"{sid}-{n}"
            if n == 1:
                roles = ["voter", "worker"]
                kind = "voter"
            elif si == 0 and n == 2:
                roles = ["entry", "worker"]
                kind = "entry"
            elif n == count and count >= 3 and si != 0:
                roles = ["spare"]
                kind = "spare"
            else:
                roles = ["worker"]
                kind = "worker"
            cpu, mem, disk = SPECS[kind]
            price = None if srv in NO_PRICE else {"cents": PRICES[cur][kind], "currency": cur}
            state = {"state": "active"}
            if srv == "fra-b-2":
                state = {"state": "quarantined", "reason": "clock off by 1.4 s; repair stopped at step 3 (makestep)", "since": hlc(T0 - 26 * MIN)}
            if srv in DEAD:
                state = {"state": "dead", "since": hlc(T0 - DEAD[srv] * MIN)}
            servers[srv] = {
                "id": srv, "cell": cid, "site": sid,
                "address": f"{rng.choice(['203.0.113', '198.51.100', '192.0.2'])}.{rng.randint(10, 250)}",
                "roles": roles, "public_key": key(),
                "os": "Debian 13" if (ci + si + n) % 2 == 0 else "Ubuntu 24.04",
                "cpu": cpu, "memory_mb": mem, "disk_gb": disk, "price": price, "state": state,
                "joined": hlc(T0 - rng.randint(20, 110) * DAY),
            }
            order.append(srv)

levels = {
    "production": {"id": "production", "name": "Production", "kind": {"kind": "production"}, "priority": 100, "servers": None, "domain_prefix": None, "resource_share": 100},
    "staging": {"id": "staging", "name": "Staging", "kind": {"kind": "staging", "from": "production"}, "priority": 10, "servers": None, "domain_prefix": "stage", "resource_share": 25},
    "internal": {"id": "internal", "name": "Internal tools", "kind": {"kind": "production"}, "priority": 50, "servers": None, "domain_prefix": None, "resource_share": 20},
}

apps = {}
for level, items in APPS.items():
    apps[level] = {}
    for app, (version, prev, comps, acells) in items.items():
        apps[level][app] = {
            "level": level, "app": app, "manifest": manifest(level, app, comps, acells, version), "version": version,
            "deployed": hlc(T0 - rng.randint(1, 9) * DAY - rng.randint(0, 20) * HOUR),
            "previous_version": prev, "previous_manifest": manifest(level, app, comps, acells, prev),
        }


def live(srv):
    s = servers[srv]
    return s["state"]["state"] == "active" and srv not in DEAD


assignments = []
unplaced = []
load = {s: 0 for s in servers}
for level, items in APPS.items():
    for app, (version, prev, comps, acells) in items.items():
        for cell in acells:
            workers = [s for s in order if servers[s]["cell"] == cell and "worker" in servers[s]["roles"] and live(s)]
            for comp, replicas in comps.items():
                chosen = sorted(workers, key=lambda s: (load[s], s))[:replicas]
                for slot, srv in enumerate(chosen):
                    load[srv] += 1
                    assignments.append({"level": level, "app": app, "component": comp, "cell": cell, "server": srv, "slot": slot})
                if len(chosen) < replicas:
                    unplaced.append({"level": level, "app": app, "component": comp, "cell": cell, "missing": replicas - len(chosen)})

rtt_cells = {}
for (a, b), v in RTT.items():
    rtt_cells[(a, b)] = v
    rtt_cells[(b, a)] = v


def cell_rtt(a, b):
    if (a, b) in rtt_cells:
        return rtt_cells[(a, b)]
    ca, cb = cells[a]["geo"], cells[b]["geo"]
    import math
    la1, la2 = math.radians(ca["lat"]), math.radians(cb["lat"])
    dla = la2 - la1
    dlo = math.radians(cb["lon"] - ca["lon"])
    h = math.sin(dla / 2) ** 2 + math.cos(la1) * math.cos(la2) * math.sin(dlo / 2) ** 2
    km = 2 * 6371 * math.asin(math.sqrt(h))
    return round(km / 75 + 4, 1)


PROC_POOL = {
    "voter": [("etcd", 3, 9, 900), ("openbao", 1, 4, 600), ("prometheus", 4, 12, 4200), ("victoria-logs", 2, 8, 2100), ("postgres", 6, 22, 9800)],
    "worker": [("envoy", 3, 11, 450), ("conmon", 0, 2, 30)],
    "entry": [("envoy", 6, 18, 620), ("ziti-edge-router", 2, 7, 380), ("hickory-dns", 0, 2, 90)],
    "spare": [],
}

reports = {}
for srv in order:
    s = servers[srv]
    cell = s["cell"]
    if cell == "singapore" or srv in DEAD:
        continue
    kind = "voter" if "voter" in s["roles"] else "entry" if "entry" in s["roles"] else "spare" if "spare" in s["roles"] else "worker"
    cpu = {"voter": rng.randint(16, 34), "worker": rng.randint(24, 61), "entry": rng.randint(9, 28), "spare": rng.randint(1, 3)}[kind]
    mem = {"voter": rng.randint(38, 66), "worker": rng.randint(31, 72), "entry": rng.randint(18, 40), "spare": rng.randint(4, 9)}[kind]
    disk = rng.randint(28, 69)
    if srv == "fra-c-1":
        disk = 88
    offset = rng.randint(-3, 3)
    clock = {"offset_ms": offset, "source": "chrony: 2 pools, 3 cell peers", "state": {"state": "good"}}
    if srv == "fra-b-2":
        offset = 1412
        clock = {"offset_ms": offset, "source": "chrony: no pool answers; cell peers only", "state": {"state": "failed", "since_ms": T0 - 26 * MIN}}
    if srv == "hel-b-2":
        offset = 184
        clock = {"offset_ms": offset, "source": "chrony: 1 pool, 3 cell peers", "state": {"state": "repairing", "step": "check that the time sources answer"}}
    if srv == "vir-a-3":
        clock = {"offset_ms": 1, "source": "chrony: 2 pools, 3 cell peers", "state": {"state": "good_since", "since_ms": T0 - 7 * MIN}}
    peers = [p for p in order if servers[p]["cell"] == cell and p != srv and p not in DEAD]
    rtt = {}
    for p in peers:
        same = servers[p]["site"] == s["site"]
        rtt[p] = round(rng.uniform(0.18, 0.42) if same else rng.uniform(0.9, 2.6), 2)
    crtt = {c: round(cell_rtt(cell, c) * rng.uniform(0.97, 1.03), 1) for c in cells if c != cell and c != "singapore"}
    if cell == "frankfurt":
        crtt.pop("singapore", None)
    instances = []
    for a in assignments:
        if a["server"] != srv:
            continue
        version = apps[a["level"]][a["app"]]["version"]
        if a["level"] == "production" and a["app"] == "messenger" and cell in ("madrid", "frankfurt"):
            version = "2026.12.4"
        healthy = not (srv == "fra-a-3" and a["component"] == "media")
        rps = round(rng.uniform(20, 260) if a["level"] == "production" else rng.uniform(0.5, 6), 1)
        instances.append({
            "level": a["level"], "app": a["app"], "component": a["component"],
            "instance": f"{a['app']}-{a['component']}-{hexid(5)}", "version": version,
            "port": rng.randint(20000, 29999), "healthy": healthy, "active": True,
            "cpu_percent": round(rng.uniform(3, 38), 1), "memory_mb": rng.randint(180, 1400),
            "requests_per_s": rps, "errors_per_s": round(rps * (0.06 if not healthy else rng.uniform(0, 0.003)), 2),
            "p95_ms": round(rng.uniform(18, 120) if healthy else 2400.0, 1),
        })
    procs = [("celliary-agent", rng.uniform(0.6, 2.4), rng.randint(60, 140)), ("ziti-router", rng.uniform(0.4, 3.1), rng.randint(70, 180)), ("chronyd", 0.1, 4)]
    for name, lo, hi, memmb in PROC_POOL[kind]:
        procs.append((name, rng.uniform(lo, hi), max(8, memmb + rng.randint(-50, 50))))
    for inst in instances:
        procs.append((f"{inst['app']}-{inst['component']}", inst["cpu_percent"], inst["memory_mb"]))
    procs.sort(key=lambda p: -p[1])
    top = [{"pid": rng.randint(300, 65000), "name": n, "cpu_percent": round(c, 1), "memory_mb": int(m)} for n, c, m in procs[:6]]
    errors = []
    if srv == "fra-c-1":
        errors = ["disk usage 88% on /var/lib/containers", "victoria-logs: slow insert, 2.1 s for 4096 rows"]
    if srv == "fra-a-3":
        errors = ["messenger-media: health check failed: connection refused (3 in a row)", "envoy: upstream messenger-media reset before headers"]
    if srv == "fra-b-2":
        errors = ["chronyd: no reply from 2.debian.pool.ntp.org", "celliary-agent: clock repair step 3 (makestep) did not converge"]
    if srv == "sao-b-2":
        errors = ["etcd: lost quorum, 1 of 3 members reachable", "patroni: demoted, no leader lock"]
    reports[srv] = {
        "server": srv, "cell": cell, "at_ms": T0 - rng.randint(400, 1800), "version": "0.1.0",
        "observation": {"up": True, "clock_offset_ms": offset, "cpu_percent": cpu, "memory_percent": mem, "disk_percent": disk},
        "net_in_bps": rng.randint(400_000, 38_000_000) if kind != "spare" else rng.randint(2_000, 9_000),
        "net_out_bps": rng.randint(300_000, 42_000_000) if kind != "spare" else rng.randint(2_000, 9_000),
        "seen": {p: T0 - rng.randint(200, 3000) for p in peers},
        "rtt_ms": rtt, "cell_rtt_ms": crtt, "cell_clock_offsets_ms": {c: rng.randint(-4, 4) for c in crtt},
        "clock": clock, "instances": instances, "top": top, "errors": errors,
    }

faces = []
for a, b in FACES:
    faces.append({"from": a, "to": b, "rtt_ms": RTT.get((a, b)) or RTT.get((b, a)) or cell_rtt(a, b)})

releases = {
    "rel-msg-4": {"id": "rel-msg-4", "level": "production", "app": "messenger", "version": "2026.12.4", "from_version": "2026.12.3",
                  "state": {"state": "wave", "wave": 1, "of": 2}, "started": hlc(T0 - 38 * MIN), "updated": hlc(T0 - 6 * MIN)},
    "rel-crm-2": {"id": "rel-crm-2", "level": "production", "app": "crm", "version": "1.8.2", "from_version": "1.8.1",
                  "state": {"state": "done"}, "started": hlc(T0 - 2 * DAY - 3 * HOUR), "updated": hlc(T0 - 2 * DAY - 2 * HOUR)},
    "rel-bil-40": {"id": "rel-bil-40", "level": "production", "app": "billing", "version": "3.4.0", "from_version": "3.3.9",
                   "state": {"state": "rolled_back", "reason": "error rate 4.1% on fra-a-2, the budget is 1%"}, "started": hlc(T0 - 5 * HOUR), "updated": hlc(T0 - 5 * HOUR + 14 * MIN)},
    "rel-stg-5": {"id": "rel-stg-5", "level": "staging", "app": "messenger", "version": "2026.12.5-rc1", "from_version": "2026.12.4",
                  "state": {"state": "canary", "server": "mad-b-2"}, "started": hlc(T0 - 3 * MIN), "updated": hlc(T0 - 2 * MIN)},
    "rel-wiki-42": {"id": "rel-wiki-42", "level": "internal", "app": "wiki", "version": "4.2.0", "from_version": "4.1.3",
                    "state": {"state": "done"}, "started": hlc(T0 - 6 * DAY), "updated": hlc(T0 - 6 * DAY + 9 * MIN)},
}

ports = {
    "port-partner": {"id": "port-partner", "target": {"kind": "role", "cell": "frankfurt", "role": "entry"}, "port": 8443, "proto": "tcp", "until_ms": T0 + 2 * HOUR, "note": "partner API test"},
    "port-turn": {"id": "port-turn", "target": {"kind": "server", "server": "mad-a-2"}, "port": 3478, "proto": "udp", "until_ms": None, "note": "TURN for calls"},
    "port-support": {"id": "port-support", "target": {"kind": "server", "server": "hel-a-1"}, "port": 22, "proto": "tcp", "until_ms": T0 + 25 * MIN, "note": "provider support session"},
}

admins = {
    "ana": {"id": "ana", "name": "Ana Ortiz", "role": "admin", "scope": {"kind": "comb"}, "public_key": key(), "adapters": ["hardware_key", "passkey"], "granted": hlc(T0 - 120 * DAY), "revoked": None, "password_phc": None, "totp_sealed": None},
    "boris": {"id": "boris", "name": "Boris Lind", "role": "operator", "scope": {"kind": "zone", "id": "eu"}, "public_key": None, "adapters": ["otp", "password"], "granted": hlc(T0 - 80 * DAY), "revoked": None, "password_phc": "set", "totp_sealed": "set"},
    "chen": {"id": "chen", "name": "Chen Wei", "role": "viewer", "scope": {"kind": "level", "id": "staging"}, "public_key": key(), "adapters": ["key_file"], "granted": hlc(T0 - 40 * DAY), "revoked": None, "password_phc": None, "totp_sealed": None},
    "eva": {"id": "eva", "name": "Eva Moreau", "role": "admin", "scope": {"kind": "level", "id": "production"}, "public_key": None, "adapters": ["otp", "passkey"], "granted": hlc(T0 - 30 * DAY), "revoked": None, "password_phc": "set", "totp_sealed": "set"},
    "dmitri": {"id": "dmitri", "name": "Dmitri Volkov", "role": "operator", "scope": {"kind": "zone", "id": "us"}, "public_key": None, "adapters": ["password"], "granted": hlc(T0 - 70 * DAY), "revoked": hlc(T0 - 3 * DAY), "password_phc": "set", "totp_sealed": None},
}

costs = {
    "cost-egress": {"id": "cost-egress", "scope": {"kind": "comb"}, "name": "Backup egress", "monthly": {"cents": 14000, "currency": "EUR"}},
    "cost-dns": {"id": "cost-dns", "scope": {"kind": "comb"}, "name": "DNS provider", "monthly": {"cents": 2000, "currency": "USD"}},
    "cost-xconnect": {"id": "cost-xconnect", "scope": {"kind": "cell", "cell": "frankfurt"}, "name": "Cross-connect", "monthly": {"cents": 15000, "currency": "EUR"}},
    "cost-ix": {"id": "cost-ix", "scope": {"kind": "cell", "cell": "virginia"}, "name": "IX port", "monthly": {"cents": 30000, "currency": "USD"}},
}

alerts = {
    "alert-sao-quorum": {"id": "alert-sao-quorum", "cell": "sao-paulo", "severity": "critical", "key": "sao-paulo/quorum", "text": "Voters answer on 1 site of sao-paulo; two are needed", "raised": hlc(T0 - 13 * MIN), "resolved": None},
    "alert-sao-entry": {"id": "alert-sao-entry", "cell": "sao-paulo", "severity": "critical", "key": "sao-paulo/entry", "text": "No entry server of sao-paulo is up", "raised": hlc(T0 - 14 * MIN), "resolved": None},
    "alert-fra-disk": {"id": "alert-fra-disk", "cell": "frankfurt", "severity": "warning", "key": "frankfurt/server/fra-c-1/disk", "text": "fra-c-1 disk is 88% full", "raised": hlc(T0 - 2 * HOUR), "resolved": None},
    "alert-fra-clock": {"id": "alert-fra-clock", "cell": "frankfurt", "severity": "warning", "key": "frankfurt/server/fra-b-2/clock", "text": "fra-b-2 clock repair failed; the server is quarantined", "raised": hlc(T0 - 26 * MIN), "resolved": None},
    "alert-sin-silent": {"id": "alert-sin-silent", "cell": "singapore", "severity": "warning", "key": "singapore/silent", "text": "singapore stopped answering", "raised": hlc(T0 - 12 * MIN), "resolved": None},
    "alert-cert": {"id": "alert-cert", "cell": None, "severity": "info", "key": "cert/crm.acme.example", "text": "Certificate for crm.acme.example renews in 9 days", "raised": hlc(T0 - 5 * HOUR), "resolved": None},
    "alert-hel-old": {"id": "alert-hel-old", "cell": "helsinki", "severity": "warning", "key": "helsinki/server/hel-c-1/down", "text": "hel-c-1 is down", "raised": hlc(T0 - 6 * DAY), "resolved": hlc(T0 - 6 * DAY + 10 * MIN)},
}

drills = {
    "drill-kill-vir": {"id": "drill-kill-vir", "kind": {"kind": "kill_server", "server": "vir-b-2"}, "at_ms": T0 + 2 * DAY + 3 * HOUR, "state": {"state": "scheduled"}},
    "drill-cut-hel": {"id": "drill-cut-hel", "kind": {"kind": "cut_site", "cell": "helsinki", "site": "hel-c"}, "at_ms": T0 - 6 * DAY, "state": {"state": "done", "report": "Site hel-c was cut for 10 min. The cell stayed healthy, 0 failed requests, etcd elected a new leader in 1.8 s."}},
    "drill-fail-mad": {"id": "drill-fail-mad", "kind": {"kind": "cell_failover", "cell": "madrid", "guardian": "frankfurt"}, "at_ms": T0 - 1 * DAY, "state": {"state": "skipped", "reason": "frankfurt was in danger when the drill was due"}},
    "drill-kill-fra": {"id": "drill-kill-fra", "kind": {"kind": "kill_server", "server": "fra-a-3"}, "at_ms": T0 - 12 * DAY, "state": {"state": "stopped", "reason": "unexpected error: media health check failed on fra-a-2"}},
}

conflicts = [
    {"key": "server/fra-b-2/roles", "winner": {"origin": "fra-a-1", "seq": 412}, "loser": {"origin": "sin-a-1", "seq": 77}, "winner_kind": "server_set_roles", "loser_kind": "server_set_roles", "at": hlc(T0 - 3 * DAY)},
    {"key": "cost/cost-egress", "winner": {"origin": "mad-a-1", "seq": 1022}, "loser": {"origin": "vir-a-1", "seq": 301}, "winner_kind": "cost_set", "loser_kind": "cost_set", "at": hlc(T0 - 9 * DAY)},
]
rejected = [{"id": {"origin": "vir-a-1", "seq": 305}, "kind": "port_open", "reason": "admin dmitri was revoked"}]

state = {
    "comb": {"id": "acme", "name": "Acme", "root_public": key(), "root_threshold": None, "created": hlc(T0 - 121 * DAY)},
    "cells": cells, "sites": sites, "servers": servers, "levels": levels, "apps": apps, "releases": releases,
    "ports": ports, "admins": admins, "costs": costs,
    "dns": {"mode": "provider", "provider": "cloudflare", "secret_ref": "openbao:comb/dns/cloudflare"},
    "certs": {"acme.example": {"mode": "acme_dns"}, "crm.acme.example": {"mode": "acme_http"}, "pay.acme.example": {"mode": "uploaded", "secret_ref": "openbao:production/pay-cert"}},
    "alerts": alerts, "drills": drills, "takeovers": [], "settings": {},
    "rotations": [{"scope": {"kind": "comb"}, "reason": "scheduled 90-day rotation", "at": hlc(T0 - 17 * DAY)}],
    "conflicts": conflicts, "rejected": rejected, "last": hlc(T0 - MIN),
}

journal = []
seqs = {}


def entry(ms, origin, author, action, cell=None, committed=True, rejected_reason=None, root=False, seq=None):
    if seq is None:
        seqs[origin] = seqs.get(origin, 0) + 1
        seq = seqs[origin]
    journal.append({
        "entry": {
            "id": {"origin": origin, "seq": seq}, "hlc": hlc(ms, rng.randint(0, 3)), "cell": cell,
            "author": author, "seen": {}, "action": action, "split_confirmed": False,
            "root_sigs": [key()] if root else [], "sig": key() + key(),
        },
        "committed": committed, "rejected": rejected_reason,
    })


ROOT = {"kind": "root"}


def adm(a):
    return {"kind": "admin", "id": a}


def ctl(c):
    return {"kind": "controller", "id": c}


t = T0 - 121 * DAY
entry(t, "mad-a-1", ROOT, {"type": "comb_init", "comb": "acme", "name": "Acme", "root_public": state["comb"]["root_public"]}, root=True)
for ci, (cid, name, zone, city, lat, lon, cur, site_list) in enumerate(CELLS):
    t = T0 - 120 * DAY + ci * HOUR
    entry(t, "mad-a-1", ROOT, {"type": "cell_create", "cell": cid, "name": name, "zone": zone, "city": city, "geo": {"lat": lat, "lon": lon}, "guardians": [], "s3": {"kind": "bundled"}}, cell=cid, root=True)
    for sid, sname, slat, slon, count in site_list:
        t += 3 * MIN
        entry(t, "mad-a-1", ROOT, {"type": "site_create", "cell": cid, "site": sid, "name": sname, "city": sname, "geo": {"lat": slat, "lon": slon}}, cell=cid, root=True)
for srv in order:
    s = servers[srv]
    entry(s["joined"]["wall_ms"], "mad-a-1", adm("ana"), {"type": "server_join", "server": srv, "cell": s["cell"], "site": s["site"], "address": s["address"], "roles": s["roles"], "public_key": s["public_key"], "os": s["os"], "cpu": s["cpu"], "memory_mb": s["memory_mb"], "disk_gb": s["disk_gb"]}, cell=s["cell"])
for aid, a in admins.items():
    entry(a["granted"]["wall_ms"], "mad-a-1", ROOT if a["scope"]["kind"] == "comb" else adm("ana"), {"type": "admin_grant", "admin": aid, "name": a["name"], "role": a["role"], "scope": a["scope"], "public_key": a["public_key"], "adapters": a["adapters"]}, root=a["scope"]["kind"] == "comb")
for lid, l in levels.items():
    entry(T0 - 100 * DAY, "mad-a-1", adm("ana"), {"type": "level_create", "level": lid, "name": l["name"], "kind": l["kind"], "priority": l["priority"], "servers": None, "domain_prefix": l["domain_prefix"], "resource_share": l["resource_share"]})
for cid in cells:
    entry(T0 - 95 * DAY, "mad-a-1", adm("ana"), {"type": "cell_set_guardians", "cell": cid, "guardians": cells[cid]["guardians"]}, cell=cid)
entry(T0 - 94 * DAY, "mad-a-1", adm("ana"), {"type": "dns_set", "mode": state["dns"]})
for d, m in state["certs"].items():
    entry(T0 - 93 * DAY, "mad-a-1", adm("ana"), {"type": "cert_set", "domain": d, "mode": m})
for srv in order:
    s = servers[srv]
    if s["price"]:
        entry(T0 - 90 * DAY + rng.randint(0, 10) * HOUR, "mad-a-1", adm("boris"), {"type": "server_set_price", "server": srv, "price": s["price"]}, cell=s["cell"])
for cid_, c in costs.items():
    entry(T0 - 60 * DAY, "mad-a-1", adm("ana"), {"type": "cost_set", "item": c})
for level, items in apps.items():
    for app, a in items.items():
        entry(a["deployed"]["wall_ms"], "mad-a-1", adm("eva" if level == "production" else "ana"), {"type": "app_deploy", "level": level, "app": app, "manifest": a["manifest"], "version": a["version"]})
for rid, r in releases.items():
    entry(r["started"]["wall_ms"], "mad-a-1", adm("eva"), {"type": "release_start", "release": rid, "level": r["level"], "app": r["app"], "version": r["version"], "from_version": r["from_version"]})
    entry(r["updated"]["wall_ms"], "mad-a-1", ctl("madrid"), {"type": "release_progress", "release": rid, "state": r["state"]}, cell="madrid")
entry(T0 - 6 * DAY - 2 * HOUR, "hel-a-1", adm("boris"), {"type": "drill_schedule", "drill": "drill-cut-hel", "kind": drills["drill-cut-hel"]["kind"], "at_ms": T0 - 6 * DAY}, cell="helsinki")
entry(T0 - 6 * DAY + 11 * MIN, "hel-a-1", ctl("helsinki"), {"type": "drill_update", "drill": "drill-cut-hel", "state": drills["drill-cut-hel"]["state"]}, cell="helsinki")
entry(T0 - 2 * DAY, "mad-a-1", adm("ana"), {"type": "drill_schedule", "drill": "drill-fail-mad", "kind": drills["drill-fail-mad"]["kind"], "at_ms": T0 - DAY})
entry(T0 - DAY, "mad-a-1", ctl("madrid"), {"type": "drill_update", "drill": "drill-fail-mad", "state": drills["drill-fail-mad"]["state"]}, cell="madrid")
entry(T0 - 1 * HOUR, "mad-a-1", adm("ana"), {"type": "drill_schedule", "drill": "drill-kill-vir", "kind": drills["drill-kill-vir"]["kind"], "at_ms": drills["drill-kill-vir"]["at_ms"]})
entry(T0 - 3 * DAY, "mad-a-1", adm("ana"), {"type": "admin_revoke", "admin": "dmitri"})
entry(T0 - 3 * DAY + 2 * HOUR, "vir-a-1", adm("dmitri"), {"type": "port_open", "rule": {"id": "port-dmitri", "target": {"kind": "server", "server": "vir-a-2"}, "port": 9000, "proto": "tcp", "until_ms": None, "note": "debug"}}, cell="virginia", rejected_reason="admin dmitri was revoked", seq=305)
entry(T0 - 3 * DAY, "fra-a-1", adm("boris"), {"type": "server_set_roles", "server": "fra-b-2", "roles": ["worker"]}, cell="frankfurt", seq=412)
entry(T0 - 3 * DAY - 40 * MIN, "sin-a-1", adm("boris"), {"type": "server_set_roles", "server": "fra-b-2", "roles": ["worker", "spare"]}, cell="singapore", seq=77)
entry(T0 - 17 * DAY, "mad-a-1", ctl("madrid"), {"type": "secrets_rotate", "scope": {"kind": "comb"}, "reason": "scheduled 90-day rotation"})
for pid, p in ports.items():
    entry(T0 - 30 * MIN if p["until_ms"] else T0 - 20 * DAY, "mad-a-1", adm("boris" if pid != "port-turn" else "ana"), {"type": "port_open", "rule": p})
for aid, a in sorted(alerts.items(), key=lambda kv: kv[1]["raised"]["wall_ms"]):
    origin = {"sao-paulo": "sao-c-1", "frankfurt": "fra-a-1", "singapore": "mad-a-1", "helsinki": "hel-a-1"}.get(a["cell"] or "", "mad-a-1")
    raiser = a["cell"] if a["cell"] and a["cell"] != "singapore" else "madrid"
    entry(a["raised"]["wall_ms"], origin, ctl(raiser), {"type": "alert_raise", "alert": aid, "cell": a["cell"], "severity": a["severity"], "key": a["key"], "text": a["text"]}, cell=a["cell"])
    if a["resolved"]:
        entry(a["resolved"]["wall_ms"], origin, ctl(raiser), {"type": "alert_resolve", "alert": aid}, cell=a["cell"])
entry(T0 - 26 * MIN, "fra-a-1", ctl("frankfurt"), {"type": "server_quarantine", "server": "fra-b-2", "reason": servers["fra-b-2"]["state"]["reason"]}, cell="frankfurt")
for srv, m in DEAD.items():
    entry(T0 - m * MIN + 2 * MIN, "sao-c-1", ctl("sao-paulo"), {"type": "server_dead", "server": srv}, cell="sao-paulo")
entry(T0 - 9 * MIN, "mad-a-1", adm("ana"), {"type": "note", "text": "sao-paulo: provider confirms a power incident on two sites; waiting for an ETA before failover"})
entry(T0 - 2 * MIN, "mad-a-1", ctl("madrid"), {"type": "alert_raise", "alert": "alert-mad-note", "cell": "madrid", "severity": "info", "key": "madrid/backup", "text": "Nightly backup to frankfurt took 41 min"}, cell="madrid", committed=False)
state["alerts"]["alert-mad-note"] = {"id": "alert-mad-note", "cell": "madrid", "severity": "info", "key": "madrid/backup", "text": "Nightly backup to frankfurt took 41 min", "raised": hlc(T0 - 2 * MIN), "resolved": None}
journal.sort(key=lambda r: (r["entry"]["hlc"]["wall_ms"], r["entry"]["hlc"]["counter"], r["entry"]["id"]["origin"], r["entry"]["id"]["seq"]))

SERVICES = [
    ("envoy-edge", 2050, 0.21, 22, 88, 190),
    ("messenger-api", 1840, 0.12, 18, 74, 160),
    ("messenger-media", 310, 2.4, 42, 210, 480),
    ("messenger-push", 220, 0.05, 6, 19, 41),
    ("crm-web", 96, 0.3, 35, 140, 320),
    ("crm-worker", 40, 0.0, 90, 260, 610),
    ("billing-api", 58, 0.8, 28, 95, 240),
    ("billing-ledger", 31, 0.0, 12, 41, 88),
    ("postgresql", 2600, 0.01, 1.2, 4.8, 12),
    ("rivet", 3100, 0.0, 0.4, 1.1, 2.3),
    ("seaweedfs", 280, 0.9, 8, 46, 130),
    ("iggy", 60, 0.0, 1.8, 6.2, 14),
]
EDGES = [
    ("envoy-edge", "messenger-api", 1790, 0.1, 74), ("envoy-edge", "crm-web", 96, 0.3, 140), ("envoy-edge", "billing-api", 58, 0.8, 95),
    ("envoy-edge", "messenger-media", 300, 2.4, 210),
    ("messenger-api", "postgresql", 1400, 0.01, 5), ("messenger-api", "rivet", 2900, 0.0, 1.1), ("messenger-api", "messenger-push", 220, 0.05, 19),
    ("messenger-media", "seaweedfs", 280, 0.9, 46),
    ("crm-web", "crm-worker", 40, 0.0, 260), ("crm-web", "postgresql", 610, 0.0, 6), ("crm-worker", "iggy", 60, 0.0, 6), ("crm-worker", "postgresql", 210, 0.0, 9),
    ("billing-api", "billing-ledger", 31, 0.0, 41), ("billing-api", "postgresql", 180, 0.02, 4), ("billing-ledger", "postgresql", 90, 0.0, 3),
    ("messenger-api", "messenger-media", 120, 1.2, 160),
]
CELL_OF = {"envoy-edge": "madrid", "messenger-api": "madrid", "messenger-media": "frankfurt", "messenger-push": "madrid", "crm-web": "madrid", "crm-worker": "frankfurt", "billing-api": "frankfurt", "billing-ledger": "helsinki", "postgresql": "madrid", "rivet": "madrid", "seaweedfs": "frankfurt", "iggy": "frankfurt"}

services = [{"service": n, "requests_per_s": r, "error_rate": e, "p50_ms": a, "p95_ms": b, "p99_ms": c, "cells": sorted({CELL_OF[n], "virginia"} if n.startswith("messenger") else {CELL_OF[n]})} for n, r, e, a, b, c in SERVICES]
svc_map = {
    "nodes": [{"id": n, "requests_per_s": r, "error_rate": e} for n, r, e, a, b, c in SERVICES],
    "edges": [{"source": s, "target": d, "calls_per_s": r, "error_rate": e, "p95_ms": p} for s, d, r, e, p in EDGES],
}

TRACES = [
    ("messenger-api", "POST /v1/messages", 412, False, [
        ("envoy-edge", "ingress", 0, 412, False, None),
        ("messenger-api", "POST /v1/messages", 4, 404, False, 0),
        ("rivet", "GET session", 8, 1, False, 1),
        ("postgresql", "INSERT messages", 12, 6, False, 1),
        ("messenger-api", "fan-out", 20, 31, False, 1),
        ("messenger-push", "push batch", 24, 22, False, 4),
        ("messenger-media", "PUT /blobs", 55, 340, False, 1),
        ("seaweedfs", "PUT volume 7", 61, 322, False, 6),
    ]),
    ("crm-web", "GET /deals", 820, False, [
        ("envoy-edge", "ingress", 0, 820, False, None),
        ("crm-web", "GET /deals", 3, 815, False, 0),
        ("postgresql", "SELECT deals", 9, 612, False, 1),
        ("crm-web", "render", 624, 180, False, 1),
    ]),
    ("billing-api", "POST /invoices", 1210, True, [
        ("envoy-edge", "ingress", 0, 1210, True, None),
        ("billing-api", "POST /invoices", 2, 1205, True, 0),
        ("postgresql", "BEGIN", 6, 1, False, 1),
        ("billing-ledger", "post entry", 9, 1180, True, 1),
        ("postgresql", "SELECT FOR UPDATE ledger", 12, 1150, True, 3),
    ]),
    ("messenger-api", "GET /v1/sync", 96, False, [
        ("envoy-edge", "ingress", 0, 96, False, None),
        ("messenger-api", "GET /v1/sync", 2, 92, False, 0),
        ("rivet", "GET cursor", 4, 1, False, 1),
        ("postgresql", "SELECT updates", 7, 71, False, 1),
        ("messenger-api", "encode", 80, 12, False, 1),
    ]),
    ("messenger-media", "PUT /blobs", 1930, True, [
        ("envoy-edge", "ingress", 0, 1930, True, None),
        ("messenger-media", "PUT /blobs", 3, 1925, True, 0),
        ("seaweedfs", "assign fid", 6, 4, False, 1),
        ("seaweedfs", "PUT volume 3", 12, 1900, True, 1),
    ]),
    ("crm-worker", "job export", 3420, False, [
        ("crm-worker", "job export", 0, 3420, False, None),
        ("iggy", "poll events", 2, 14, False, 0),
        ("postgresql", "COPY deals", 20, 2950, False, 0),
        ("seaweedfs", "PUT export.csv", 2980, 420, False, 0),
    ]),
]

traces = {}
slow = []
for i, (svc, name, dur, err, spans) in enumerate(TRACES):
    tid = hexid(32)
    ts = T0 - rng.randint(2, 90) * MIN
    ids = [hexid(16) for _ in spans]
    rows = []
    for j, (s, n, st, d, e, parent) in enumerate(spans):
        rows.append({"span_id": ids[j], "parent_span_id": ids[parent] if parent is not None else None, "service": s, "name": n,
                     "start_ms": st, "duration_ms": d, "status": "error" if e else "ok", "cell": CELL_OF[s],
                     "server": rng.choice([x for x in order if servers[x]["cell"] == CELL_OF[s] and "worker" in servers[x]["roles"]])})
    traces[tid] = {"trace_id": tid, "ts_ms": ts, "service": svc, "name": name, "duration_ms": dur, "spans": rows}
    slow.append({"trace_id": tid, "service": svc, "name": name, "duration_ms": dur, "ts_ms": ts, "cell": CELL_OF[svc], "status": "error" if err else "ok"})

err_rows = []
ERR_MSGS = [
    ("messenger-media", "upstream connect error: connection refused (fra-a-3)", 41),
    ("messenger-media", "PUT /blobs: timeout after 1.9 s writing volume 3", 7),
    ("billing-ledger", "could not serialize access due to concurrent update", 12),
    ("billing-api", "POST /invoices: 500 ledger did not answer in time", 9),
    ("crm-web", "GET /deals/9921: 404 deal not found", 3),
    ("messenger-api", "rate limit for account group g-7781 reached", 22),
]
trace_ids = list(traces.keys())
for svc, msg, count in ERR_MSGS:
    err_rows.append({"ts_ms": T0 - rng.randint(1, 50) * MIN, "service": svc, "message": msg, "count": count,
                     "trace_id": rng.choice(trace_ids), "cell": CELL_OF[svc]})
err_rows.sort(key=lambda r: -r["ts_ms"])

LOG_TEMPLATES = [
    ("info", "production", "messenger", "api", "GET /v1/sync 200 {ms} ms"),
    ("info", "production", "messenger", "api", "POST /v1/messages 201 {ms} ms"),
    ("warn", "production", "messenger", "media", "slow upload: {ms} ms for 4.2 MB"),
    ("error", "production", "messenger", "media", "health check failed: connection refused"),
    ("info", "production", "crm", "web", "GET /deals 200 {ms} ms"),
    ("info", "production", "crm", "worker", "export job finished in {ms} ms"),
    ("warn", "production", "billing", "ledger", "retrying transaction after serialization failure"),
    ("error", "production", "billing", "api", "POST /invoices 500: ledger timeout"),
    ("info", None, None, "celliary-agent", "release 2026.12.4: switched routes to the new instance"),
    ("info", None, None, "chronyd", "selected source 10.8.0.{n}, offset {ms} us"),
    ("warn", None, None, "envoy", "upstream reset: messenger-media, retrying on another copy"),
    ("info", "staging", "messenger", "api", "GET /v1/sync 200 {ms} ms"),
    ("info", "internal", "wiki", "web", "GET /pages/runbooks 200 {ms} ms"),
]
logs = []
log_servers = [s for s in order if s not in DEAD and servers[s]["cell"] != "singapore"]
for i in range(160):
    sev, level, app, comp, msg = rng.choice(LOG_TEMPLATES)
    srv = rng.choice(log_servers)
    if comp == "media" and sev == "error":
        srv = "fra-a-3"
    logs.append({"ts_ms": T0 - rng.randint(5, 2 * HOUR // 1000) * 1000, "cell": servers[srv]["cell"], "server": srv,
                 "level": level, "app": app, "component": comp, "severity": sev,
                 "message": msg.format(ms=rng.randint(3, 900), n=rng.randint(2, 9)),
                 "trace_id": rng.choice(trace_ids) if rng.random() < 0.15 else None})
logs.sort(key=lambda r: -r["ts_ms"])

fixture = {
    "base_ms": T0,
    "me": {"server": "mad-a-1", "cell": "madrid"},
    "admin": admins["ana"],
    "state": state,
    "reports": reports,
    "assignments": assignments,
    "unplaced": unplaced,
    "unreachable": [{"cell": "singapore", "since_ms": T0 - 12 * MIN}],
    "faces": faces,
    "journal": journal,
    "apm": {"services": services, "map": svc_map, "traces": traces, "slow": slow, "errors": err_rows, "templates": LOG_TEMPLATES},
    "logs": logs,
}

out = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).with_name("demo.json")
out.write_text(json.dumps(fixture, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
print(f"{out}: {out.stat().st_size} bytes, {len(servers)} servers, {len(journal)} journal entries")
