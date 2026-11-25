#!/usr/bin/env python3
"""Derive the reference wire vectors pinned in `wire_vectors.rs` (issue #186).

Independent, line-by-line transliteration of the ET:Legacy C reference (commit 9a1318e):
`src/qcommon/huffman.c` (Huff_addRef / increment / swap / swaplist / send / Huff_transmit /
Huff_Compress), `src/qcommon/msg.c` (msg_hData, MSG_WriteBits, MSG_WriteString, MSG_HashKey,
MSG_WriteDeltaKey, MSG_WriteDeltaUsercmdKey, MSG_WriteDeltaEntity, MSG_WriteDeltaPlayerstate and
the entityStateFields / playerStateFields tables, parsed from the C source) and
`src/client/cl_net_chan.c` (CL_Netchan_Encode / CL_Netchan_Decode). It shares no code with
etgold-net and reads only the C sources.

Usage: python3 -I wire_vectors_derive.py /path/to/etlegacy > constants.rs
"""
import os, re, struct, sys

ETL = sys.argv[1]
SRC = open(os.path.join(ETL, 'src/qcommon/msg.c')).read()
m = re.search(r'int msg_hData\[256\]\s*=\s*\{(.*?)\};', SRC, re.S)
body = re.sub(r'//[^\n]*', '', m.group(1))
HDATA = [int(x) for x in re.findall(r'\d+', body)]
assert len(HDATA) == 256, len(HDATA)
HMAX = 256; NYT = HMAX; INTERNAL = HMAX + 1

class Node:
    __slots__ = ('left','right','parent','next','prev','head','weight','symbol','id')
    def __init__(s, i):
        s.left=s.right=s.parent=s.next=s.prev=None; s.head=None; s.weight=0; s.symbol=0; s.id=i

class FreeLink:
    def __init__(s, nxt): s.nxt = nxt

class Huff:
    def __init__(s):
        s.nodeList = [Node(i) for i in range(768)]
        s.nodePtrs = [None]*768   # cells
        s.blocNode = 0; s.blocPtrs = 0; s.freelist = None
        s.loc = [None]*(HMAX+1)
        t = s.nodeList[s.blocNode]; s.blocNode += 1
        s.tree = s.lhead = s.ltail = s.loc[NYT] = t
        t.symbol = NYT; t.weight = 0
    def get(s, cell):
        v = s.nodePtrs[cell]
        assert not isinstance(v, FreeLink), 'deref of freed cell'
        return v
    def setc(s, cell, v): s.nodePtrs[cell] = v
    def get_ppnode(s):
        if s.freelist is None:
            c = s.blocPtrs; s.blocPtrs += 1; return c
        c = s.freelist
        v = s.nodePtrs[c]; assert isinstance(v, FreeLink)
        s.freelist = v.nxt
        return c
    def free_ppnode(s, c):
        s.nodePtrs[c] = FreeLink(s.freelist); s.freelist = c
    def swap(s, n1, n2):
        p1, p2 = n1.parent, n2.parent
        if p1:
            if p1.left is n1: p1.left = n2
            else: p1.right = n2
        else: s.tree = n2
        if p2:
            if p2.left is n2: p2.left = n1
            else: p2.right = n1
        else: s.tree = n1
        n1.parent = p2; n2.parent = p1
    def swaplist(s, n1, n2):
        p = n1.next; n1.next = n2.next; n2.next = p
        p = n1.prev; n1.prev = n2.prev; n2.prev = p
        if n1.next is n1: n1.next = n2
        if n2.next is n2: n2.next = n1
        if n1.next: n1.next.prev = n1
        if n2.next: n2.next.prev = n2
        if n1.prev: n1.prev.next = n1
        if n2.prev: n2.prev.next = n2
    def increment(s, node):
        if node is None: return
        if node.next is not None and node.next.weight == node.weight:
            lnode = s.get(node.head)
            if lnode is not node.parent:
                s.swap(lnode, node)
            s.swaplist(lnode, node)
        if node.prev and node.prev.weight == node.weight:
            s.setc(node.head, node.prev)
        else:
            s.setc(node.head, None)
            s.free_ppnode(node.head)
        node.weight += 1
        if node.next and node.next.weight == node.weight:
            node.head = node.next.head
        else:
            node.head = s.get_ppnode(); s.setc(node.head, node)
        if node.parent:
            s.increment(node.parent)
            if node.prev is node.parent:
                s.swaplist(node, node.parent)
                if s.get(node.head) is node:
                    s.setc(node.head, node.parent)
    def addRef(s, ch):
        if s.loc[ch] is None:
            tnode = s.nodeList[s.blocNode]; s.blocNode += 1
            tnode2 = s.nodeList[s.blocNode]; s.blocNode += 1
            tnode2.symbol = INTERNAL; tnode2.weight = 1
            tnode2.next = s.lhead.next
            if s.lhead.next:
                s.lhead.next.prev = tnode2
                if s.lhead.next.weight == 1:
                    tnode2.head = s.lhead.next.head
                else:
                    tnode2.head = s.get_ppnode(); s.setc(tnode2.head, tnode2)
            else:
                tnode2.head = s.get_ppnode(); s.setc(tnode2.head, tnode2)
            s.lhead.next = tnode2; tnode2.prev = s.lhead
            tnode.symbol = ch; tnode.weight = 1
            tnode.next = s.lhead.next
            if s.lhead.next:
                s.lhead.next.prev = tnode
                if s.lhead.next.weight == 1:
                    tnode.head = s.lhead.next.head
                else:
                    tnode.head = s.get_ppnode(); s.setc(tnode.head, tnode2)
            else:
                tnode.head = s.get_ppnode(); s.setc(tnode.head, tnode)
            s.lhead.next = tnode; tnode.prev = s.lhead
            tnode.left = tnode.right = None
            if s.lhead.parent:
                if s.lhead.parent.left is s.lhead: s.lhead.parent.left = tnode2
                else: s.lhead.parent.right = tnode2
            else:
                s.tree = tnode2
            tnode2.right = tnode; tnode2.left = s.lhead
            tnode2.parent = s.lhead.parent
            s.lhead.parent = tnode.parent = tnode2
            s.loc[ch] = tnode
            s.increment(tnode2.parent)
        else:
            s.increment(s.loc[ch])
    def code(s, node):
        bits = []
        while node.parent:
            bits.append(1 if node.parent.right is node else 0); node = node.parent
        return bits[::-1]

class BitBuf:
    def __init__(s, size=70000): s.data = bytearray(size); s.bloc = 0
    def add_bit(s, bit):
        y = s.bloc >> 3; x = s.bloc & 7; s.bloc += 1
        if not x: s.data[y] = 0
        s.data[y] |= bit << x

def send(h, node, child, buf, maxoffset, trunc):
    if node.parent: send(h, node.parent, node, buf, maxoffset, trunc)
    if child:
        if buf.bloc >= maxoffset:
            buf.bloc = maxoffset + 1; trunc[0] = True; return
        buf.add_bit(1 if node.right is child else 0)

def huff_transmit(h, ch, buf, maxoffset, trunc):
    if h.loc[ch] is None:
        huff_transmit(h, NYT, buf, maxoffset, trunc)
        for i in range(7, -1, -1): buf.add_bit((ch >> i) & 1)
    else:
        send(h, h.loc[ch], None, buf, maxoffset, trunc)

def huff_compress(data):
    h = Huff(); size = len(data)
    buf = BitBuf(); buf.data[0] = size >> 8; buf.data[1] = size & 0xff; buf.bloc = 16
    trunc = [False]
    for ch in data:
        huff_transmit(h, ch, buf, size << 3, trunc); h.addRef(ch)
    final_bloc = buf.bloc
    buf.bloc += 8
    return bytes(buf.data[:buf.bloc >> 3]), trunc[0], final_bloc

_MSG = None
def msg_huff():
    global _MSG
    if _MSG is None:
        h = Huff()
        for i in range(256):
            for _ in range(HDATA[i]): h.addRef(i)
        _MSG = h
    return _MSG

class Msg:
    """MSG_* writer in bitstream (non-OOB) mode."""
    def __init__(s, maxsize=32768):
        s.buf = BitBuf(maxsize + 8); s.maxsize = maxsize; s.cursize = 0
        s.huff = msg_huff()
    def write_bits(s, value, bits):
        assert bits != 0 and -31 <= bits <= 32
        if bits < 0: bits = -bits
        value &= (0xffffffff >> (32 - bits))
        if bits & 7:
            nbits = bits & 7
            for _ in range(nbits):
                # Huff_putBit
                x = s.buf.bloc >> 3; y = s.buf.bloc & 7
                if not y: s.buf.data[x] = 0
                s.buf.data[x] |= (value & 1) << y; s.buf.bloc += 1
                value >>= 1
            bits -= nbits
        if bits:
            for _ in range(0, bits, 8):
                trunc = [False]
                send(s.huff, s.huff.loc[value & 0xff], None, s.buf, s.maxsize << 3, trunc)
                assert not trunc[0]
                value >>= 8
        s.cursize = (s.buf.bloc >> 3) + 1
    def byte(s, v): s.write_bits(v, 8)
    def short(s, v): s.write_bits(v, 16)
    def long(s, v): s.write_bits(v, 32)
    def string(s, st, limit=1024):
        b = st.encode('latin-1') if isinstance(st, str) else st
        if len(b) >= limit:
            s.byte(0); return
        for c in b:
            if c == ord('%'): c = ord('.')
            s.byte(c)
        s.byte(0)
    def bytes(s):
        return bytes(s.buf.data[:s.cursize]), s.buf.bloc

def hx(b): return ', '.join('0x%02x' % x for x in b)

def table(name, prefix):
    m = re.search(r'netField_t %s\[\]\s*=\s*\{(.*?)\n\};' % name, SRC, re.S)
    rows = re.findall(r'\{\s*%s\(([^)]*)\),\s*([^,]+),\s*0\s*\}' % prefix, m.group(1))
    out = []
    for f, bits in rows:
        bits = bits.strip()
        bits = {'GENTITYNUM_BITS': 10, 'ANIM_BITS': 10}.get(bits, None) if not re.match(r'-?\d+$', bits) else int(bits)
        assert bits is not None
        out.append((f, bits))
    return out
ENT = table('entityStateFields', 'NETF')
PS = table('playerStateFields', 'PSF')
assert len(ENT) == 71 and len(PS) == 77, (len(ENT), len(PS))
FLOAT_INT_BITS = 13; FLOAT_INT_BIAS = 1 << 12
def f2i(f): return struct.unpack('<i', struct.pack('<f', f))[0]
def i2f(i): return struct.unpack('<f', struct.pack('<i', i))[0]

def write_delta_entity(msg, frm, to, force, number_from=None):
    """frm/to: dict field->raw int (floats given as raw via f2i). number separate."""
    if to is None:
        msg.write_bits(number_from, 10); msg.write_bits(1, 1); return
    lc = 0
    for i, (f, b) in enumerate(ENT):
        if frm.get(f, 0) != to.get(f, 0): lc = i + 1
    if lc == 0:
        if not force: return
        msg.write_bits(to['number'], 10); msg.write_bits(0, 1); msg.write_bits(0, 1); return
    msg.write_bits(to['number'], 10); msg.write_bits(0, 1); msg.write_bits(1, 1)
    msg.byte(lc)
    for i in range(lc):
        f, b = ENT[i]
        fv, tv = frm.get(f, 0), to.get(f, 0)
        if fv == tv:
            msg.write_bits(0, 1); continue
        msg.write_bits(1, 1)
        if b == 0:
            full = i2f(tv); trunc = int(full)
            if full == 0.0:
                msg.write_bits(0, 1)
            else:
                msg.write_bits(1, 1)
                if trunc == full and 0 <= trunc + FLOAT_INT_BIAS < (1 << FLOAT_INT_BITS):
                    msg.write_bits(0, 1); msg.write_bits(trunc + FLOAT_INT_BIAS, FLOAT_INT_BITS)
                else:
                    msg.write_bits(1, 1); msg.write_bits(tv, 32)
        else:
            if tv == 0: msg.write_bits(0, 1)
            else:
                msg.write_bits(1, 1); msg.write_bits(tv, b)

def write_delta_ps(msg, frm, to, arrays):
    """arrays: dict name->{index:value} differences vs zeroed from (from is NULL dummy)."""
    lc = 0
    for i, (f, b) in enumerate(PS):
        if frm.get(f, 0) != to.get(f, 0): lc = i + 1
    msg.byte(lc)
    for i in range(lc):
        f, b = PS[i]
        fv, tv = frm.get(f, 0), to.get(f, 0)
        if fv == tv:
            msg.write_bits(0, 1); continue
        msg.write_bits(1, 1)
        if b == 0:
            full = i2f(tv); trunc = int(full)
            if trunc == full and 0 <= trunc + FLOAT_INT_BIAS < (1 << FLOAT_INT_BITS):
                msg.write_bits(0, 1); msg.write_bits(trunc + FLOAT_INT_BIAS, FLOAT_INT_BITS)
            else:
                msg.write_bits(1, 1); msg.write_bits(tv, 32)
        else:
            msg.write_bits(tv, b)
    def mask(d):
        m = 0
        for k in d: m |= 1 << k
        return m
    st, pe, ho, pw = (arrays.get(k, {}) for k in ('stats', 'persistant', 'holdable', 'powerups'))
    if st or pe or ho or pw:
        msg.write_bits(1, 1)
        for d in (st, pe, ho):
            if d:
                msg.write_bits(1, 1); msg.short(mask(d))
                for k in sorted(d): msg.short(d[k])
            else: msg.write_bits(0, 1)
        if pw:
            msg.write_bits(1, 1); msg.short(mask(pw))
            for k in sorted(pw): msg.long(pw[k])
        else: msg.write_bits(0, 1)
    else:
        msg.write_bits(0, 1)
    am = arrays.get('ammo', {})
    if am:
        msg.write_bits(1, 1)
        for j in range(4):
            grp = {k - 16*j: v for k, v in am.items() if 16*j <= k < 16*(j+1)}
            if grp:
                msg.write_bits(1, 1); msg.short(mask(grp))
                for k in sorted(grp): msg.short(grp[k])
            else: msg.write_bits(0, 1)
    else:
        msg.write_bits(0, 1)
    ac = arrays.get('ammoclip', {})
    for j in range(4):
        grp = {k - 16*j: v for k, v in ac.items() if 16*j <= k < 16*(j+1)}
        if grp:
            msg.write_bits(1, 1); msg.short(mask(grp))
            for k in sorted(grp): msg.short(grp[k])
        else: msg.write_bits(0, 1)

def write_delta_key(msg, key, old, new, bits):
    if old == new: msg.write_bits(0, 1); return
    msg.write_bits(1, 1); msg.write_bits(new ^ key, bits)

def to_i32(x):
    x &= 0xffffffff
    return x - (1 << 32) if x & 0x80000000 else x

def hash_key(s, maxlen, strip):
    h = 0
    for i, c in enumerate(s[:maxlen]):
        if c == 0: break
        sc = c - 256 if c >= 128 else c   # signed char
        if (strip and (c & 0x80)) or c == ord('%'):
            h += ord('.') * (119 + i)
        else:
            h += sc * (119 + i)
        h = to_i32(h)
    # arithmetic shifts on signed int
    return to_i32(h ^ (h >> 10) ^ (h >> 20))

def cl_encode(data, challenge, server_id, msg_ack, cmd):
    data = bytearray(data); s = cmd + b'\0'
    if len(data) <= 12: return bytes(data)
    index = 0; key = (challenge ^ server_id ^ msg_ack) & 0xff
    for i in range(12, len(data)):
        if not s[index]: index = 0
        key = (key ^ ((s[index] << (i & 1)) & 0xff)) & 0xff
        index += 1
        data[i] ^= key
    return bytes(data)
def cl_decode(packet, challenge, cmd, strip):
    # packet includes 4-byte sequence header; readcount = 4 after Netchan_Process
    data = bytearray(packet); s = bytearray(cmd + b'\0')
    seq = int.from_bytes(data[0:4], 'little')
    key = (challenge ^ seq) & 0xff
    index = 0
    for i in range(4 + 4, len(data)):
        if not s[index]: index = 0
        if (strip and s[index] > 127) or s[index] == ord('%'): s[index] = ord('.')
        key = (key ^ ((s[index] << (i & 1)) & 0xff)) & 0xff
        index += 1
        data[i] ^= key
    return bytes(data)

def ucmd(m, key, frm, to):
    d = to['serverTime'] - frm['serverTime']
    if d < 256: m.write_bits(1, 1); m.write_bits(d, 8)
    else: m.write_bits(0, 1); m.write_bits(to['serverTime'], 32)
    if all(frm[k] == to[k] for k in frm if k != 'serverTime'):
        m.write_bits(0, 1); return
    key = to_i32(key ^ to['serverTime'])
    m.write_bits(1, 1)
    for k, bits in [('a0',16),('a1',16),('a2',16),('fwd',8),('right',8),('up',8),('buttons',8),('wbuttons',8),('weapon',8),('flags',8),('dt',3),('ident',8)]:
        write_delta_key(m, key, frm[k], to[k], bits)


h = msg_huff()
codes = [''.join(map(str, h.code(h.loc[c]))) for c in range(256)]
print('const MSG_HUFF_CODES: &str = "\\')
rows = [' '.join(codes[i:i + 8]) for i in range(0, 256, 8)]
print(' \\\n'.join('    ' + r for r in rows) + '";')

out = []
def hexconst(name, data):
    out.append('const %s: &str = "\\' % name)
    for i in range(0, len(data), 24):
        chunk = ' '.join('%02x' % b for b in data[i:i+24])
        end = ' \\' if i + 24 < len(data) else '";'
        out.append('    ' + chunk + end)
def msgconst(name, m):
    b, bit = m.bytes(); n = (bit + 7) // 8
    out.append('/// %d bits.' % bit)
    hexconst(name, b[:n]); return b[:n], bit
info = {}
c = b'"\\protocol\\84\\qport\\27961\\challenge\\424242\\name\\ETGoldPlayer\\rate\\25000\\snaps\\20\\cl_wwwDownload\\1"'
comp, trunc, fb = huff_compress(c); assert not trunc and fb % 8
hexconst('CONNECT_HUFF_COMPRESS', comp)

m = Msg(); m.long(777); m.long(42); m.long(1); m.byte(4); m.long(1); m.string(b'cp 777 @ 12345'); m.byte(5)
clientmsg, _ = msgconst('CLIENT_COMMAND_MSG', m)
m = Msg(); m.write_bits(5, 3); m.write_bits(513, 10); m.write_bits(-77, -8); m.write_bits(-12345, -16); m.write_bits(0x12345678, 32); m.write_bits(1, 1)
msgconst('MIXED_WIDTHS', m)
for strip in (False, True):
    m = Msg(); s = 'say café 100%'.encode()
    if strip: s = bytes((ord('.') if (x & 0x80) else x) for x in s)
    m.string(s); m.long(-2)
    msgconst('HIGH_ASCII_STRING_STRIP' if strip else 'HIGH_ASCII_STRING_KEEP', m)
for s, strip in [(b'print "Welcome to ETGold\\n"', False), ('say café 100%'.encode(), False), ('say café 100%'.encode(), True)]:
    out.append('// HASH %r strip=%s -> %d' % (s, strip, hash_key(s, 32, strip)))

ent42 = {'number': 42, 'eType': 1, 'eFlags': 0x10, 'pos.trType': 2, 'pos.trBase[0]': f2i(128.0), 'pos.trBase[1]': f2i(-64.5)}
ent42b = dict(ent42); ent42b['pos.trBase[1]'] = 0; ent42b['modelindex'] = 7
m = Msg(); write_delta_entity(m, {}, ent42, True); msgconst('ENTITY_FROM_NULL', m)
m = Msg(); write_delta_entity(m, ent42, ent42b, False); msgconst('ENTITY_DELTA', m)
m = Msg(); write_delta_entity(m, ent42b, None, True, number_from=42); msgconst('ENTITY_REMOVE', m)
m = Msg(); write_delta_entity(m, ent42b, dict(ent42b), True); msgconst('ENTITY_FORCED_UNCHANGED', m)
ps = {'commandTime': 1000, 'pm_flags': 0x40, 'pm_time': -50, 'origin[0]': f2i(100.0), 'origin[1]': f2i(-200.0), 'origin[2]': f2i(24.125)}
m = Msg(); write_delta_ps(m, {}, ps, {'stats': {0: 100}, 'ammo': {8: 90}, 'ammoclip': {8: 30}}); msgconst('PLAYERSTATE_FROM_NULL', m)

key0 = to_i32(0x55AA3311 ^ 42 ^ hash_key(b'print "Welcome to ETGold\\n"', 32, False))
out.append('// KEY0 %d' % key0)
frm = dict(serverTime=0, a0=0, a1=0, a2=0, fwd=0, right=0, up=0, buttons=0, wbuttons=0, weapon=0, flags=0, dt=0, ident=0)
to = dict(serverTime=1108, a0=0, a1=16384, a2=0, fwd=127, right=-127, up=0, buttons=0x41, wbuttons=0, weapon=8, flags=0, dt=2, ident=0)
to2 = dict(to); to2['serverTime'] = 1116; to2['buttons'] = 0x40
m = Msg(); ucmd(m, key0, frm, to); ucmd(m, key0, to, to2); msgconst('USERCMDS', m)

base5 = {'number': 5, 'eType': 4, 'pos.trBase[0]': f2i(100.0), 'pos.trBase[1]': f2i(200.0), 'pos.trBase[2]': f2i(300.0), 'modelindex': 2, 'solid': 0x00ffffff}
m = Msg(); m.long(0); m.byte(2); m.long(1)
m.byte(3); m.short(0); m.string(b'\\mapname\\oasis\\protocol\\84', 8192)
m.byte(3); m.short(1); m.string(b'\\sv_serverid\\777\\sv_pure\\0', 8192)
m.byte(4); write_delta_entity(m, {}, base5, True)
m.byte(8); m.long(3); m.long(0x55AA3311); m.byte(8)
msgconst('GAMESTATE_MSG', m)
ent5 = dict(base5); ent5['pos.trBase[0]'] = f2i(110.0)
ent12 = {'number': 12, 'eType': 1, 'pos.trBase[0]': f2i(500.0), 'pos.trBase[1]': f2i(-250.5), 'pos.trBase[2]': f2i(32.0), 'weapon': 8}
ps2 = {'commandTime': 1000, 'origin[0]': f2i(64.0), 'origin[1]': f2i(128.0), 'origin[2]': f2i(24.0), 'clientNum': 3}
m = Msg(); m.long(1)
m.byte(5); m.long(2); m.string(b'print "Welcome to ETGold\\n"')
m.byte(7); m.long(1050); m.byte(0); m.byte(0); m.byte(2); m.byte(0xff); m.byte(0x0f)
write_delta_ps(m, {}, ps2, {'stats': {0: 100}, 'ammoclip': {8: 30}})
write_delta_entity(m, base5, ent5, True); write_delta_entity(m, {}, ent12, True)
m.write_bits(1023, 10); m.byte(8)
msgconst('SNAPSHOT_MSG', m)
m = Msg(); m.long(1); m.byte(6); m.short(-1); m.string(b'http://127.0.0.1/legacy/x.pk3'); m.long(4096); m.long(1); m.byte(8)
dl_www, _ = msgconst('DOWNLOAD_WWW_MSG', m)
m = Msg(); m.long(1); m.byte(6); m.short(0); m.long(-1); m.string(b'Cannot autodownload official pk3 file "etmain/pak0.pk3"'); m.byte(8)
msgconst('DOWNLOAD_ERROR_MSG', m)
m = Msg(); m.long(1); m.byte(6); m.short(0); m.long(5); m.short(3); [m.byte(x) for x in b'PK\x03']; m.byte(8)
msgconst('DOWNLOAD_BLOCK0_MSG', m)

ch = 0x1A2B3C4D
hexconst('CLIENT_COMMAND_MSG_ENCODED', cl_encode(clientmsg, ch, 777, 42, b'print "Welcome to ETGold\\n"'))
pkt = (3).to_bytes(4, 'little') + dl_www
hexconst('DOWNLOAD_WWW_DECODED_SEQ3', cl_decode(pkt, ch, b'cp 777 @ 12345', False)[4:])
pkt7 = (7).to_bytes(4, 'little') + dl_www
hexconst('DOWNLOAD_WWW_DECODED_SEQ7', cl_decode(pkt7, ch, b'cp 777 @ 12345', False)[4:])
hexconst('DOWNLOAD_WWW_DECODED_KEEP_HIGH', cl_decode(pkt, ch, 'say café 100%'.encode(), False)[4:])
hexconst('DOWNLOAD_WWW_DECODED_STRIP_HIGH', cl_decode(pkt, ch, 'say café 100%'.encode(), True)[4:])
print('\n'.join(out))
