"""Put our server's public key in place of one of the client's pinned keys, in the running game.

    python -I tools/swap_pin.py <pin_hex.txt> [--check]

Run it after every launch, once the game shows its title screen and before any login call. Root and the
NUC Device (MuMu instance 3) are assumed; the network block must already be on.

The client compares the server certificate's public key (upper-case hex of the PKCS#1 DER) with four
built-in keys. The first is stored as a 540-character hex string literal (index 1570). Until the client
first uses its certificate check, that literal only exists as bytes in the decrypted metadata copy in
memory, so we overwrite those bytes and the client later builds the string from ours. If the string
object already exists (the check ran before), we overwrite the object's text instead. Same length both
ways, nothing else moves. A restart of the game undoes it.

The built-in key is never printed or saved by this tool.
"""
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))  # -I leaves the script folder out
import nucenv

ADB, DEV = nucenv.ADB, nucenv.DEV
PKG = "com.pinkcore.bb.erolabs"

META_MAGIC = bytes.fromhex("af1bb1fa1f000000")  # metadata magic + version 31
LIT_IDX = 1570          # string literal of the first pinned key
LIT_LEN = 540
LIT_SLOT = 0x73A3130    # its metadata slot in libil2cpp (image offset)
UNRESOLVED = (5 << 29) | (LIT_IDX << 1) | 1
STRING_SLOT = 0x73AD310  # a slot known to hold a resolved System.String ("GET"), for the class pointer


def su(cmd):
    r = subprocess.run([ADB, "-s", DEV, "exec-out", f"su -c '{cmd}'"], capture_output=True)
    return r.stdout


class Proc:
    def __init__(self):
        pids = su(f"pidof {PKG}").split()
        if not pids:
            sys.exit("game is not running")
        for p in pids:
            p = p.decode()
            maps = su(f"cat /proc/{p}/maps").decode().splitlines()
            lib = [int(l.split("-")[0], 16) for l in maps if "libil2cpp.so" in l and l.startswith("4000")]
            if lib:
                self.pid, self.maps, self.base = p, maps, min(lib)
                return
        sys.exit("no game process has libil2cpp mapped yet (wait for the title screen)")

    def mem(self, addr, n):
        blk = 16
        a0 = addr // blk
        cnt = (addr + n + blk - 1) // blk - a0
        d = su(f"dd if=/proc/{self.pid}/mem bs={blk} skip={a0} count={cnt} 2>/dev/null")
        return d[addr - a0 * blk: addr - a0 * blk + n]

    def u64(self, addr):
        return int.from_bytes(self.mem(addr, 8), "little")

    def u32(self, addr):
        return int.from_bytes(self.mem(addr, 4), "little")

    def write(self, addr, data):
        fd, local = tempfile.mkstemp()
        with os.fdopen(fd, "wb") as f:
            f.write(data)
        remote = "/data/local/tmp/swap_pin.bin"
        subprocess.run([ADB, "-s", DEV, "push", local, remote], capture_output=True, check=True)
        os.remove(local)
        su(f"dd if={remote} of=/proc/{self.pid}/mem bs=1 seek={addr} conv=notrunc 2>/dev/null; rm {remote}")
        if self.mem(addr, len(data)) != data:
            sys.exit(f"write to {addr:#x} did not stick")

    def metadata_base(self):
        for l in self.maps:
            f = l.split()
            if len(f) > 5 or f[1] != "rw-p":
                continue
            lo, hi = (int(x, 16) for x in f[0].split("-"))
            if hi - lo >= 0x800000 and self.mem(lo, 8) == META_MAGIC:
                return lo
        sys.exit("decrypted metadata copy not found in memory")


def main():
    pin = open(sys.argv[1]).read().strip()
    check = "--check" in sys.argv
    if len(pin) != LIT_LEN or not pin.startswith("3082010A0282010100"):
        sys.exit("pin_hex.txt is not a 540-char RSA-2048 PKCS#1 hex key")
    want = pin.encode("ascii")

    p = Proc()
    print(f"game pid {p.pid}, libil2cpp at {p.base:#x}")
    slot = p.u64(p.base + LIT_SLOT)

    if slot == UNRESOLVED:
        m = p.metadata_base()
        lit_off, data_off = p.u32(m + 8), p.u32(m + 16)
        ln = p.u32(m + lit_off + LIT_IDX * 8)
        di = p.u32(m + lit_off + LIT_IDX * 8 + 4)
        if ln != LIT_LEN:
            sys.exit(f"literal {LIT_IDX} has length {ln}, expected {LIT_LEN}; different build?")
        addr = m + data_off + di
        cur = p.mem(addr, LIT_LEN)
        print(f"key literal not built yet; metadata copy at {m:#x}, literal bytes at {addr:#x}")
        if cur == want:
            print("already swapped")
        elif not cur.startswith(b"3082010A0282010100"):
            sys.exit("literal bytes do not look like a hex RSA key; not touching them")
        elif check:
            print("built-in key in place (not swapped)")
        else:
            p.write(addr, want)
            print("swapped: literal now holds our key")
        return

    # The string object exists already: overwrite its UTF-16 text.
    obj = slot
    klass = p.u64(p.u64(p.base + STRING_SLOT))
    if p.u64(obj) != klass or p.u32(obj + 0x10) != LIT_LEN:
        sys.exit(f"slot holds {slot:#x}, which is not the {LIT_LEN}-char key string; not touching it")
    addr = obj + 0x14
    cur = p.mem(addr, 2 * LIT_LEN)
    want16 = pin.encode("utf-16le")
    print(f"key string already built at {obj:#x}")
    if cur == want16:
        print("already swapped")
    elif check:
        print("built-in key in place (not swapped)")
    else:
        p.write(addr, want16)
        print("swapped: string object now holds our key")


if __name__ == "__main__":
    main()
