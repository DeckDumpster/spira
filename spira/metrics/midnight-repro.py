#!/usr/bin/env python3
"""Does a VictoriaMetrics restarted in the last hour of a day lose series after midnight UTC?

    midnight-repro.py run VERSION@HH:MM[,HH:MM...][!kill]...
        one throwaway store each, restarted at those virtual times; !kill restarts it uncleanly
    midnight-repro.py compat OLD NEW         OLD writes, NEW reads a copy, OLD reads what NEW left

Each store is the version's own binary in a container whose wall clock is shifted, so a run takes as
long as from START to the last check. `run ... @none` never restarts. x86_64 and rootless podman only.
"""
import argparse
import ctypes
import datetime
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request

IMAGE = "docker.io/victoriametrics/victoria-metrics:"
HOST_IMAGE = "docker.io/library/python:3.12-slim"
METRICS, PER_METRIC = 200, 22  # 4400, as many as the store this is about
CHURN = 200  # further series that are new at each push
DAY = datetime.datetime(2027, 3, 10, tzinfo=datetime.timezone.utc)
MIDNIGHT = int(DAY.timestamp()) + 86400


# --- inside the container: run a program with CLOCK_REALTIME shifted -------------------------------
# Go reads the clock through the vDSO, so the tracer hides the vDSO and answers the syscall itself.

PTRACE_TRACEME, PTRACE_CONT, PTRACE_GETREGS, PTRACE_SETREGS, PTRACE_SETOPTIONS = 0, 7, 12, 13, 0x4200
OPTIONS = 0x80 | 0x2 | 0x4 | 0x8 | 0x10 | 0x100000  # seccomp, fork, vfork, clone, exec, exit-kill
EVENT_EXEC, EVENT_SECCOMP, WALL = 4, 7, 0x40000000
NR_CLOCK_GETTIME = 228
REGS = ("r15 r14 r13 r12 rbp rbx r11 r10 r9 r8 rax rcx rdx rsi rdi orig_rax rip cs eflags rsp ss "
        "fs_base gs_base ds es fs gs").split()


class Regs(ctypes.Structure):
    _fields_ = [(name, ctypes.c_ulonglong) for name in REGS]


class Insn(ctypes.Structure):
    _fields_ = [("code", ctypes.c_ushort), ("jt", ctypes.c_ubyte), ("jf", ctypes.c_ubyte), ("k", ctypes.c_uint)]


class Prog(ctypes.Structure):
    _fields_ = [("len", ctypes.c_ushort), ("filter", ctypes.POINTER(Insn))]


def tracer(offset_ns, argv):
    libc = ctypes.CDLL(None, use_errno=True)
    libc.ptrace.argtypes = [ctypes.c_long, ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p]

    def ptrace(request, pid, data=None):
        libc.ptrace(request, pid, None, data)

    child = os.fork()
    if child == 0:
        ptrace(PTRACE_TRACEME, 0)
        os.kill(os.getpid(), signal.SIGSTOP)
        # Trap only clock_gettime(CLOCK_REALTIME or _COARSE).
        code = (Insn * 7)(
            Insn(0x20, 0, 0, 0), Insn(0x15, 0, 4, NR_CLOCK_GETTIME), Insn(0x20, 0, 0, 16),
            Insn(0x15, 1, 0, 0), Insn(0x15, 0, 1, 5),
            Insn(0x06, 0, 0, 0x7FF00000), Insn(0x06, 0, 0, 0x7FFF0000))
        libc.prctl(38, 1, 0, 0, 0)
        if libc.prctl(22, 2, ctypes.byref(Prog(len(code), code)), 0, 0):
            sys.exit("tracer: seccomp refused")
        os.execv(argv[0], argv)
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, lambda s, _: os.kill(child, s))
    os.waitpid(child, 0)
    ptrace(PTRACE_SETOPTIONS, child, OPTIONS)
    ptrace(PTRACE_CONT, child)
    known = {child}
    while True:
        pid, status = os.waitpid(-1, WALL)
        if not os.WIFSTOPPED(status):
            if pid == child:
                sys.exit(os.waitstatus_to_exitcode(status))
            known.discard(pid)
            continue
        sig, event, forward = os.WSTOPSIG(status), status >> 16, 0
        regs = Regs()
        if event == EVENT_EXEC:
            ptrace(PTRACE_GETREGS, pid, ctypes.byref(regs))
            with open(f"/proc/{pid}/mem", "r+b", buffering=0) as mem:
                def word(at):
                    mem.seek(at)
                    return int.from_bytes(mem.read(8), "little")
                at = regs.rsp + 8 * (word(regs.rsp) + 2)
                while word(at):
                    at += 8
                at += 8
                while word(at):
                    if word(at) == 33:  # AT_SYSINFO_EHDR -> AT_IGNORE
                        mem.seek(at)
                        mem.write((1).to_bytes(8, "little"))
                    at += 16
        elif event == EVENT_SECCOMP:
            ptrace(PTRACE_GETREGS, pid, ctypes.byref(regs))
            sec, nsec = divmod(time.time_ns() + offset_ns, 10**9)
            with open(f"/proc/{pid}/mem", "r+b", buffering=0) as mem:
                mem.seek(regs.rsi)
                mem.write(sec.to_bytes(8, "little") + nsec.to_bytes(8, "little"))
            regs.orig_rax, regs.rax = 2**64 - 1, 0
            ptrace(PTRACE_SETREGS, pid, ctypes.byref(regs))
        elif not event:
            if sig == signal.SIGSTOP and pid not in known:
                known.add(pid)
            else:
                forward = sig
        ptrace(PTRACE_CONT, pid, forward)


# --- on the host ------------------------------------------------------------------------------------

def podman(*args):
    return subprocess.run(["podman", *args], check=True, capture_output=True, text=True).stdout.strip()


def binary(version, root):
    path = os.path.join(root, "vm-" + version)
    if not os.path.exists(path):
        made = podman("create", IMAGE + version)
        podman("cp", made + ":/victoria-metrics-prod", path)
        podman("rm", made)
    return path


class Store:
    def __init__(self, name, version, data, offset, root):
        self.name, self.version, self.offset = name, version, offset
        podman("run", "-d", "--name", name, "-p", "127.0.0.1::8428", "-e", "GOMAXPROCS=1",
               "-v", f"{binary(version, root)}:/victoria-metrics-prod:ro", "-v", f"{data}:/storage",
               "-v", f"{os.path.abspath(__file__)}:/repro.py:ro", HOST_IMAGE,
               "python3", "-I", "/repro.py", "tracer", str(int(offset * 1e9)), "/victoria-metrics-prod",
               "-storageDataPath=/storage", "-retentionPeriod=30d", "-httpListenAddr=:8428",
               "-inmemoryDataFlushInterval=1m", "-search.latencyOffset=0s")
        self.ready()

    def now(self):
        return time.time() + self.offset

    def ready(self):
        self.url = "http://" + podman("port", self.name, "8428/tcp").splitlines()[0]
        until = time.monotonic() + 60
        while True:
            try:
                return self.get("/health")
            except OSError:
                if time.monotonic() > until:
                    raise
                time.sleep(0.2)

    def get(self, path, body=None, **params):
        url = self.url + path + ("?" + urllib.parse.urlencode(params) if params else "")
        with urllib.request.urlopen(url, data=body, timeout=60) as r:
            return r.read().decode()

    def restart(self, kill=False):
        if kill:
            podman("kill", self.name)
            podman("wait", self.name)
        else:
            podman("stop", "-t", "75", self.name)
        podman("start", self.name)
        self.ready()

    def push(self, prefix="repro_metric", days_ago=0, churn=None):
        at = int((self.now() - days_ago * 86400) * 1000)
        lines = [f'{prefix}_{m:03d}{{series="{s}"}} 1 {at}'
                 for m in range(METRICS) for s in range(PER_METRIC)]
        if churn is not None:
            lines += [f'repro_churn{{series="{churn}-{s}"}} 1 {at}' for s in range(CHURN)]
        self.get("/api/v1/import/prometheus", "\n".join(lines).encode())

    def found(self, window, at=None, selector='{__name__=~"repro_(metric|added)_.*"}'):
        answer = self.get("/api/v1/query", query=f"last_over_time({selector}[{window}])",
                          time=f"{at or self.now():.3f}", nocache="1")
        return {(r["metric"].get("__name__"), r["metric"]["series"]) for r in json.loads(answer)["data"]["result"]}

    def version_said(self):
        return next(line for line in self.get("/metrics").splitlines() if line.startswith("vm_app_version"))

    def remove(self):
        subprocess.run(["podman", "rm", "-f", "-t", "75", self.name], capture_output=True)


def clock(at):
    return datetime.datetime.fromtimestamp(at, datetime.timezone.utc).strftime("%H:%M:%S")


def say(*words):
    print(*words, flush=True)


def one(spec, index, args, offset, root, failed):
    version, restart = spec.split("@")
    kill = restart.endswith("!kill")
    restarts = []
    if restart != "none":
        for said in restart.removesuffix("!kill").split(","):
            hour, minute = map(int, said.split(":"))
            restarts.append(int(DAY.timestamp()) + hour * 3600 + minute * 60)
    names = [f"repro_metric_{m:03d}" for m in range(METRICS)]
    data = os.path.join(root, f"data-{index}")
    os.mkdir(data)
    store = None
    try:
        store = Store(f"vm-midnight-repro-{os.getpid()}-{index}", version, data, offset, root)
        say(spec, "started at virtual", clock(store.now()), store.version_said())
        # A store in service holds the days before this one.
        store.push(days_ago=2)
        store.push(days_ago=1)
        checks = [MIDNIGHT + 60 * m for m in args.checks]
        worst, pushes = 0, 0
        while checks:
            began = time.monotonic()
            if restarts and store.now() >= restarts[0]:
                restarts.pop(0)
                store.restart(kill)
                say(spec, "restarted at virtual", clock(store.now()))
            store.push(churn=pushes)
            pushes += 1
            # Alert rules ask for each metric by name all day, which fills the query caches.
            for name in names:
                store.found("5m", selector=name)
            if store.now() >= checks[0]:
                checks.pop(0)
                time.sleep(2)
                at = store.now()
                short, long = store.found("5m", at), store.found("30m", at)
                by_name = set().union(*(store.found("5m", at, name) for name in names))
                hidden, hidden_by_name = len(long - short), len(long - by_name)
                worst = max(worst, hidden, hidden_by_name)
                say(spec, f"virtual {clock(at)}: found over 30m {len(long)}, over 5m {len(short)},",
                    f"hidden {hidden}, hidden when asked for by name {hidden_by_name}")
            # waits-on: the next push of a steady series; ends with the last check
            time.sleep(max(0, args.every - (time.monotonic() - began)))
        say(spec, f"RESULT {version} restart {restart}: at most {worst} of {METRICS * PER_METRIC} series hidden")
    except Exception as e:  # one store's failure must not read as a clean result
        failed.append(spec)
        say(spec, "FAILED", repr(e), getattr(e, "stderr", ""))
    finally:
        if store:
            store.remove()


def run(args, root):
    hour, minute = map(int, args.start.split(":"))
    offset = DAY.timestamp() + hour * 3600 + minute * 60 - time.time()
    for spec in args.specs:
        binary(spec.split("@")[0], root)
    failed = []
    threads = [threading.Thread(target=one, args=(s, i, args, offset, root, failed))
               for i, s in enumerate(args.specs)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    return 1 if failed else 0


def compat(args, root):
    offset = MIDNIGHT - 12 * 3600 - time.time()
    data, copy = os.path.join(root, "data"), os.path.join(root, "copy")
    os.mkdir(data)

    def with_store(version, path):
        return Store(f"vm-midnight-compat-{os.getpid()}", version, path, offset, root)

    def check(label, store, want, at):
        got = store.found("1h", at)
        say(f"{label}: {store.version_said()}: {len(got & want)} of {len(want)} series read")
        return want <= got

    old = with_store(args.old, data)
    old.push()
    old.get("/internal/force_flush", b"")
    time.sleep(2)
    written_at = old.now()
    want = old.found("1h", written_at)
    old.remove()
    if len(want) != METRICS * PER_METRIC:
        say("FAILED the old version did not hold what was pushed:", len(want))
        return 1
    shutil.copytree(data, copy)
    ok = True
    new = with_store(args.new, copy)
    ok &= check("new reads a copy of old data", new, want, written_at)
    new.push()
    new.push("repro_added")
    new.get("/internal/force_flush", b"")
    time.sleep(2)
    added = new.found("1h") - want
    new.remove()
    back = with_store(args.old, copy)
    ok &= check("old reads its own series back", back, want, back.now())
    ok &= check("old reads the series first seen by new", back, added, back.now())
    back.remove()
    say("RESULT compat", args.old, args.new, "ok" if ok else "FAILED")
    return 0 if ok else 1


def main():
    if sys.argv[1:2] == ["tracer"]:
        tracer(int(sys.argv[2]), sys.argv[3:])
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("mode", choices=["run", "compat"])
    parser.add_argument("specs", nargs="+", help="run: VERSION@HH:MM or VERSION@none; compat: OLD NEW")
    parser.add_argument("--start", default="22:52", help="virtual time the stores start at")
    parser.add_argument("--checks", default="6,8,12", type=lambda s: [float(m) for m in s.split(",")],
                        help="minutes after the virtual midnight to compare 5m with 30m")
    parser.add_argument("--every", default=30, type=float, help="seconds between pushes")
    args = parser.parse_args()
    root = tempfile.mkdtemp(prefix="vm-midnight-")
    try:
        if args.mode == "compat":
            args.old, args.new = args.specs
            try:
                return compat(args, root)
            finally:
                subprocess.run(["podman", "rm", "-f", "-t", "75", f"vm-midnight-compat-{os.getpid()}"],
                               capture_output=True)
        return run(args, root)
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
