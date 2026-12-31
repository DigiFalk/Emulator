import subprocess, struct, sys
elf, out = sys.argv[1:3]
d = open(elf,'rb').read()
phoff, = struct.unpack_from('<Q', d, 32); n, = struct.unpack_from('<H', d, 56)
segs = []
for i in range(n):
    t, fl, off, va, pa, fs, ms, al = struct.unpack_from('<IIQQQQQQ', d, phoff + 56*i)
    if t == 1: segs.append((va, d[off:off+fs], ms))
img = bytearray(); hdr = []
for va, data, ms in segs:
    img = img.ljust(va, b'\0'); data = data.ljust((len(data)+4095)&~4095, b'\0'); hdr.append((va, len(data))); img += data
va, data, ms = segs[-1]
bss = max(0, ((ms + 4095) & ~4095) - hdr[-1][1])
struct.pack_into('<4sIII', img, 0x10, b'NRO0', 0, len(img), 0)
for i, (a, s) in enumerate(hdr): struct.pack_into('<II', img, 0x20 + 8*i, a, s)
struct.pack_into('<I', img, 0x38, bss)
open(out, 'wb').write(img)
