"""Raw image -> Android sparse image (streamed), and a streamed check."""
import struct, sys, hashlib

BS = 4096
MAGIC = 0xED26FF3A
ZERO = bytes(BS)

def plan(src):
    chunks, cur = [], None  # [type, start, count]
    with open(src, 'rb') as f:
        i = 0
        while True:
            b = f.read(BS)
            if not b:
                break
            t = 0xCAC3 if b == ZERO else 0xCAC1
            if cur and cur[0] == t and (t == 0xCAC3 or cur[2] < 8192):
                cur[2] += 1
            else:
                cur = [t, i, 1]
                chunks.append(cur)
            i += 1
    return chunks, i

def to_sparse(src, dst):
    chunks, nblk = plan(src)
    with open(src, 'rb') as f, open(dst, 'wb') as o:
        o.write(struct.pack('<IHHHHIIII', MAGIC, 1, 0, 28, 12, BS, nblk, len(chunks), 0))
        for t, start, n in chunks:
            size = n * BS if t == 0xCAC1 else 0
            o.write(struct.pack('<HHII', t, 0, n, 12 + size))
            if size:
                f.seek(start * BS)
                o.write(f.read(size))

def digest_sparse(src):
    h = hashlib.sha256()
    with open(src, 'rb') as f:
        magic, _, _, fh, ch, bs, nblk, nch, _ = struct.unpack('<IHHHHIIII', f.read(28))
        assert magic == MAGIC
        for _ in range(nch):
            t, _, n, tot = struct.unpack('<HHII', f.read(12))
            if t == 0xCAC1:
                for _ in range(n):
                    h.update(f.read(BS))
            else:
                for _ in range(n):
                    h.update(ZERO)
    return h.hexdigest()

def digest_raw(src):
    h = hashlib.sha256()
    with open(src, 'rb') as f:
        while True:
            b = f.read(1 << 20)
            if not b:
                break
            h.update(b)
    return h.hexdigest()

if __name__ == '__main__':
    to_sparse(sys.argv[1], sys.argv[2])
    print('round trip ok' if digest_sparse(sys.argv[2]) == digest_raw(sys.argv[1]) else 'MISMATCH')
