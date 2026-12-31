#!/usr/bin/env python3
"""Maakt de testbestanden in tests/nx/data opnieuw, met qemu (Cortex-A57) als referentie.

Nodig: gcc-aarch64-linux-gnu en qemu-user. Draai vanuit de hoofdmap van het project.
Met NX_SEED=<getal> worden andere instructies geprobeerd en blijven de testbestanden ongemoeid.
Opties: [aantal per vorm] [aantal kandidaten]
"""
import collections, os, random, re, struct, subprocess as sp, sys, tempfile
from pathlib import Path

HERE = Path(__file__).parent
DATA = HERE / "data"
TMP = Path(tempfile.mkdtemp())
GCC = "aarch64-linux-gnu-gcc"
QEMU = ["qemu-aarch64", "-cpu", "cortex-a57"]
FLAGS = "-ffreestanding -nostdlib -static -fno-pie -no-pie -mcmodel=small -fno-stack-protector -fno-builtin -fno-math-errno -ffp-contract=off -mno-outline-atomics -fno-tree-loop-distribute-patterns -Wl,--no-warn-rwx-segments -Wl,--build-id=none".split()
RECORD = 24 * 8 + 32 * 16 + 512  # registers, vectoren, geheugen
SEED = os.environ.get("NX_SEED")
rng = random.Random(int(SEED or 20261231))


def run(cmd, **kw):
    return sp.run([str(c) for c in cmd], check=True, **kw)


def build(name, sources, opt):
    """Geeft (nro, verwachte uitvoer)."""
    run([GCC, *FLAGS, opt, "-DNX", "-Wl,-T," + str(HERE / "link.ld"), HERE / "start.S", *sources, "-o", TMP / f"{name}.elf"])
    run(["aarch64-linux-gnu-objcopy", "-O", "binary", "-R", ".bss", TMP / f"{name}.elf", TMP / f"{name}.nro"])
    run([GCC, *FLAGS, opt, HERE / "start.S", *sources, "-o", TMP / f"{name}.linux"])
    return TMP / f"{name}.nro", run([*QEMU, TMP / f"{name}.linux"], stdout=sp.PIPE).stdout


def fnv(data):
    h = 0xCBF29CE484222325
    for b in data:
        h = (h ^ b) * 0x100000001B3 & (1 << 64) - 1
    return h


def candidates(n):
    out = set()
    # Registers met een adres erin mogen geen invoer zijn: dat verschilt per omgeving.
    address = {20, 26, 27, 28, 29, 30}
    while len(out) < n:
        w = rng.getrandbits(32)
        rd, rn, rm, ra = w & 31, w >> 5 & 31, w >> 16 & 31, w >> 10 & 31
        kind = rng.choice(["imm", "reg", "reg", "simd", "simd", "simd", "fp", "ls", "ls", "lsv"])
        plain = lambda r: r < 16 or r == 31
        if kind == "imm":
            w = w & ~(7 << 26) | 4 << 26
            if w >> 23 & 7 < 2 or not (rd < 16 and rn < 16) or (w >> 23 & 7 == 7 and rm in address):
                continue
        elif kind == "reg":
            w = w & ~(7 << 25) | 5 << 25
            if rm in address or ra in address or not plain(rd) or not plain(rn):
                continue
            if w >> 24 & 31 == 11 and w >> 21 & 1 and 31 in (rd, rn):
                continue
        elif kind in ("simd", "fp"):
            w |= 7 << 25
            if kind == "fp":
                w = w & ~(0x7F << 24) | (0x1E + (w >> 24 & 1)) << 24 & ~(1 << 23) | w & 1 << 22
            if not (rd < 16 and rn < 16):
                continue
        elif kind == "ls":
            w = w & ~(1 << 27 | 1 << 25 | 31 << 5) | 1 << 27 | 20 << 5
            if w >> 28 & 3 == 1 or rd >= 16 or w >> 26 & 15 == 3:
                continue
            if w >> 28 & 3 == 3 and w >> 24 & 1:
                w &= ~(0xFF << 14)
            elif w >> 28 & 3 == 3 and w >> 21 & 1:
                w = w & ~(31 << 16) | 21 << 16
            elif w >> 28 & 3 == 2 or w >> 28 & 3 == 0:
                if not (w >> 26 & 1) and ra in address | {21}:
                    continue
                if w >> 28 & 3 == 0 and not w >> 26 & 1 and rm >= 16:
                    continue
        else:
            w = w & ~(0x9F << 24 | 31 << 5) | 0x0C << 24 | w & 1 << 24 | 20 << 5
            w = w & ~(31 << 16) | (rng.choice([21, 31]) << 16 if w >> 23 & 1 else 0)
        out.add(w & 0xFFFFFFFF)
    return sorted(out)


def pick(words, per_form):
    """Alleen wat de A57 kent, met een maximum per instructievorm."""
    run([GCC, "-O1", "-static", HERE / "probe.c", "-o", TMP / "probe"])
    blob = b"".join(struct.pack("<I", w) for w in words)
    ok = run([*QEMU, TMP / "probe"], input=blob, stdout=sp.PIPE).stdout
    assert len(ok) == len(words)
    words = [w for w, k in zip(words, ok) if k]
    rng.shuffle(words)
    count, out = collections.Counter(), []
    for w, text in zip(words, disassemble(words)):
        form = re.sub(r"\b([wxvqdshb])\d+", r"\1", re.sub(r"#\S+|\[\d+\]", "#", text))
        count[form] += 1
        if count[form] <= per_form:
            out.append(w)
    return out


def disassemble(words):
    (TMP / "w.bin").write_bytes(b"".join(struct.pack("<I", w) for w in words))
    text = run(["aarch64-linux-gnu-objdump", "-D", "-b", "binary", "-m", "aarch64", TMP / "w.bin"], stdout=sp.PIPE, text=True).stdout
    return [" ".join(l.split("//")[0].split()[2:]) for l in text.splitlines() if re.match(r"\s*[0-9a-f]+:\t", l)]


def fuzz_source(words):
    f32 = [0, 0x80000000, 0x3F800000, 0xBF800000, 0x7F800000, 0xFF800000, 0x7FC00001, 0xFFA00001, 0x7F800003, 1, 0x80000003, 0x3F000000,
           0xBFC00000, 0x40200000, 0x4F000000, 0xCF000000, 0x4F800000, 0x5F000000, 0x7F7FFFFF, 0x00800000, 0x42F6E979]
    f64 = [0, 1 << 63, 0x3FF0 << 48, 0xBFF0 << 48, 0x7FF0 << 48, 0xFFF0 << 48, 0x7FF8000000000001, 0xFFF4000000000001, 1, 0x3FE0 << 48,
           0xBFF8 << 48, 0x4004 << 48, 0x41E0 << 48, 0xC1E0 << 48, 0x43E0 << 48, 0xC3E0 << 48, 0x43F0 << 48, 0x7FEFFFFFFFFFFFFF, 0x405EDD2F1A9FBE77]
    pool = b""
    while len(pool) < 8192 + 1024:
        pool += rng.choice([
            lambda: rng.randbytes(16),
            lambda: struct.pack("<4I", *(rng.choice(f32) for _ in range(4))),
            lambda: struct.pack("<4f", *(rng.uniform(-300, 300) for _ in range(4))),
            lambda: struct.pack("<2Q", *(rng.choice(f64) for _ in range(2))),
            lambda: struct.pack("<2d", *(rng.uniform(-1e5, 1e5) for _ in range(2))),
            lambda: struct.pack("<2q", rng.randint(-40, 70), rng.choice([0, -1, 1 << 63 - 1, -(1 << 63), 0x80000000, 5])),
            lambda: bytes(rng.randint(0, 9) for _ in range(16)),
        ])()
    lines = [".globl main", "main:", "str x30, [sp, #-16]!", "mov x26, #0"]
    for w in words:
        lines += ["bl load", f".inst {w:#x}", "bl dump"]
    lines += ["ldr x30, [sp], #16", "ret", "load:"]
    lines += ["adrp x27, pool", "add x27, x27, :lo12:pool", "mov x28, #1336", "mul x28, x28, x26", "and x28, x28, #0x1ff0", "add x27, x27, x28",
              "adrp x28, rec", "add x28, x28, :lo12:rec", f"add x20, x28, #{RECORD - 512}"]
    for k in range(0, 512, 32):
        lines += [f"ldp q0, q1, [x27, #{k}]", f"stp q0, q1, [x20, #{k}]"]
    lines += ["add x20, x20, #256", "msr fpsr, xzr", "lsl x0, x26, #28", "msr nzcv, x0"]
    lines += [f"ldp q{k}, q{k+1}, [x27, #{k*16}]" for k in range(0, 32, 2)]
    lines += [f"ldp x{k}, x{k+1}, [x27, #{k*8+8}]" for k in range(0, 20, 2)]
    lines += [f"ldp x{k}, x{k+1}, [x27, #{k*8}]" for k in (22, 24)]
    lines += ["and x21, x26, #0x38", "ret", "dump:"]
    lines += [f"stp x{k}, x{k+1}, [x28, #{k*8}]" for k in range(0, 18, 2)]
    lines += ["mrs x0, nzcv", "str x0, [x28, #144]", "sub x0, x20, x28", "stp x0, x21, [x28, #152]", "stp x18, x19, [x28, #168]", "str x22, [x28, #184]"]
    lines += [f"str q{k}, [x28, #{192 + k*16}]" for k in range(32)]
    lines += ["mov x25, x30", "mov x0, x28", f"mov x1, #{RECORD}", "bl emit", "add x26, x26, #1", "ret x25"]
    lines += [".data", ".balign 16", "pool:"] + [".byte " + ",".join(map(str, pool[k:k + 16])) for k in range(0, len(pool), 16)]
    lines += [".bss", ".balign 64", ".space 4096", "rec:", f".space {RECORD + 4096}"]
    path = TMP / "fuzz.S"
    path.write_text("\n".join(lines) + "\n")
    return path


def main():
    DATA.mkdir(exist_ok=True)
    run(["cargo", "build", "--release", "-q", "--example", "nxrun"])
    nxrun = "target/release/examples/nxrun"
    for opt in () if SEED else ("-O0", "-O2", "-O3"):
        nro, expected = build("program", [HERE / "program.c"], opt)
        (DATA / f"program{opt}.nro").write_bytes(nro.read_bytes())
        (DATA / "program.txt").write_bytes(expected)

    per_form = int(sys.argv[1]) if len(sys.argv) > 1 else 3
    words = pick(candidates(int(sys.argv[2]) if len(sys.argv) > 2 else 150000), per_form)
    nro, _ = build("fuzz", [fuzz_source(words)], "-O0")
    got = sp.run([nxrun, nro], env={"NX_SKIP": "1"}, stdout=sp.PIPE, stderr=sp.PIPE, text=False)
    unknown = {int(x, 16) for x in re.findall(r"onbekend (\w+)", got.stderr.decode())}
    names = collections.Counter(t.split()[0] for t in disassemble(sorted(unknown)))
    print("nog niet gebouwd:", " ".join(f"{k}:{v}" for k, v in sorted(names.items())))
    words = [w for w in words if w not in unknown]
    nro, expected = build("fuzz", [fuzz_source(words)], "-O0")
    got = run([nxrun, nro], stdout=sp.PIPE, stderr=sp.PIPE).stdout
    assert len(expected) == len(words) * RECORD == len(got), (len(expected), len(words) * RECORD, len(got))
    texts, bad = disassemble(words), collections.OrderedDict()
    for k, w in enumerate(words):
        a, b = expected[k * RECORD:][:RECORD], got[k * RECORD:][:RECORD]
        if a != b:
            at = next(j for j in range(0, RECORD, 8) if a[j:j + 8] != b[j:j + 8])
            bad.setdefault(texts[k].split()[0], []).append(f"{w:08x} {texts[k]}  @{at} qemu={a[at:at+8][::-1].hex()} wij={b[at:at+8][::-1].hex()}")
    print(f"{len(words)} instructies vergeleken, {len({t.split()[0] for t in texts})} soorten, fout: {sum(map(len, bad.values()))}")
    for group in bad.values():
        print(" ", group[0], f"(+{len(group) - 1})")
    if bad:
        sys.exit(1)
    if SEED:
        return
    (DATA / "fuzz.nro").write_bytes(nro.read_bytes())
    (DATA / "fuzz.hash").write_bytes(b"".join(struct.pack("<I", fnv(expected[k * RECORD:][:RECORD]) & 0xFFFFFFFF) for k in range(len(words))))


main()
