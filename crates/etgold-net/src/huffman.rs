//! Exact id Tech 3 / Wolfenstein: Enemy Territory adaptive Huffman coding (`qcommon/huffman.c`).
//!
//! Two distinct modes exist in Protocol 84 / ET:Legacy:
//! 1. **Pre-seeded static tree** ([`msg_huffman`]): initialized with [`HuffTree::new`] and fed the
//!    canonical 256-symbol [`MSG_HDATA`] frequency table via [`HuffTree::add_ref`]. Used without
//!    further mutation by [`crate::MsgWriter`] / [`crate::MsgReader`] (`Huff_offsetTransmit` /
//!    `Huff_offsetReceive`).
//! 2. **Dynamic per-packet adaptive compression** ([`compress_slice`] / [`decompress_slice`]):
//!    starts from a fresh NYT-only tree and updates after each byte. Used by OOB `connect` packets
//!    starting at byte offset 12 (`Huff_Compress` / `Huff_Decompress`).

use std::sync::OnceLock;

use crate::error::NetError;

/// Number of byte symbols (`0..=255`).
pub const HMAX: usize = 256;
/// Not-Yet-Transmitted sentinel symbol (`HMAX`).
pub const NYT: usize = HMAX;
/// Internal tree node sentinel (`HMAX + 1`).
pub const INTERNAL_NODE: usize = HMAX + 1;
/// Maximum node pool capacity matching id Tech 3 `nodeList[768]`.
pub const MAX_HUFF_NODES: usize = 768;

/// Canonical static 256-symbol frequency table (`msg_hData`) from Wolfenstein: ET / ET:Legacy
/// `qcommon/msg.c`.
pub const MSG_HDATA: [u32; HMAX] = [
    250315, // 0
    41193,  // 1
    6292,   // 2
    7106,   // 3
    3730,   // 4
    3750,   // 5
    6110,   // 6
    23283,  // 7
    33317,  // 8
    6950,   // 9
    7838,   // 10
    9714,   // 11
    9257,   // 12
    17259,  // 13
    3949,   // 14
    1778,   // 15
    8288,   // 16
    1604,   // 17
    1590,   // 18
    1663,   // 19
    1100,   // 20
    1213,   // 21
    1238,   // 22
    1134,   // 23
    1749,   // 24
    1059,   // 25
    1246,   // 26
    1149,   // 27
    1273,   // 28
    4486,   // 29
    2805,   // 30
    3472,   // 31
    21819,  // 32
    1159,   // 33
    1670,   // 34
    1066,   // 35
    1043,   // 36
    1012,   // 37
    1053,   // 38
    1070,   // 39
    1726,   // 40
    888,    // 41
    1180,   // 42
    850,    // 43
    960,    // 44
    780,    // 45
    1752,   // 46
    3296,   // 47
    10630,  // 48
    4514,   // 49
    5881,   // 50
    2685,   // 51
    4650,   // 52
    3837,   // 53
    2093,   // 54
    1867,   // 55
    2584,   // 56
    1949,   // 57
    1972,   // 58
    940,    // 59
    1134,   // 60
    1788,   // 61
    1670,   // 62
    1206,   // 63
    5719,   // 64
    6128,   // 65
    7222,   // 66
    6654,   // 67
    3710,   // 68
    3795,   // 69
    1492,   // 70
    1524,   // 71
    2215,   // 72
    1140,   // 73
    1355,   // 74
    971,    // 75
    2180,   // 76
    1248,   // 77
    1328,   // 78
    1195,   // 79
    1770,   // 80
    1078,   // 81
    1264,   // 82
    1266,   // 83
    1168,   // 84
    965,    // 85
    1155,   // 86
    1186,   // 87
    1347,   // 88
    1228,   // 89
    1529,   // 90
    1600,   // 91
    2617,   // 92
    2048,   // 93
    2546,   // 94
    3275,   // 95
    2410,   // 96
    3585,   // 97
    2504,   // 98
    2800,   // 99
    2675,   // 100
    6146,   // 101
    3663,   // 102
    2840,   // 103
    14253,  // 104
    3164,   // 105
    2221,   // 106
    1687,   // 107
    3208,   // 108
    2739,   // 109
    3512,   // 110
    4796,   // 111
    4091,   // 112
    3515,   // 113
    5288,   // 114
    4016,   // 115
    7937,   // 116
    6031,   // 117
    5360,   // 118
    3924,   // 119
    4892,   // 120
    3743,   // 121
    4566,   // 122
    4807,   // 123
    5852,   // 124
    6400,   // 125
    6225,   // 126
    8291,   // 127
    23243,  // 128
    7838,   // 129
    7073,   // 130
    8935,   // 131
    5437,   // 132
    4483,   // 133
    3641,   // 134
    5256,   // 135
    5312,   // 136
    5328,   // 137
    5370,   // 138
    3492,   // 139
    2458,   // 140
    1694,   // 141
    1821,   // 142
    2121,   // 143
    1916,   // 144
    1149,   // 145
    1516,   // 146
    1367,   // 147
    1236,   // 148
    1029,   // 149
    1258,   // 150
    1104,   // 151
    1245,   // 152
    1006,   // 153
    1149,   // 154
    1025,   // 155
    1241,   // 156
    952,    // 157
    1287,   // 158
    997,    // 159
    1713,   // 160
    1009,   // 161
    1187,   // 162
    879,    // 163
    1099,   // 164
    929,    // 165
    1078,   // 166
    951,    // 167
    1656,   // 168
    930,    // 169
    1153,   // 170
    1030,   // 171
    1262,   // 172
    1062,   // 173
    1214,   // 174
    1060,   // 175
    1621,   // 176
    930,    // 177
    1106,   // 178
    912,    // 179
    1034,   // 180
    892,    // 181
    1158,   // 182
    990,    // 183
    1175,   // 184
    850,    // 185
    1121,   // 186
    903,    // 187
    1087,   // 188
    920,    // 189
    1144,   // 190
    1056,   // 191
    3462,   // 192
    2240,   // 193
    4397,   // 194
    12136,  // 195
    7758,   // 196
    1345,   // 197
    1307,   // 198
    3278,   // 199
    1950,   // 200
    886,    // 201
    1023,   // 202
    1112,   // 203
    1077,   // 204
    1042,   // 205
    1061,   // 206
    1071,   // 207
    1484,   // 208
    1001,   // 209
    1096,   // 210
    915,    // 211
    1052,   // 212
    995,    // 213
    1070,   // 214
    876,    // 215
    1111,   // 216
    851,    // 217
    1059,   // 218
    805,    // 219
    1112,   // 220
    923,    // 221
    1103,   // 222
    817,    // 223
    1899,   // 224
    1872,   // 225
    976,    // 226
    841,    // 227
    1127,   // 228
    956,    // 229
    1159,   // 230
    950,    // 231
    7791,   // 232
    954,    // 233
    1289,   // 234
    933,    // 235
    1127,   // 236
    3207,   // 237
    1020,   // 238
    927,    // 239
    1355,   // 240
    768,    // 241
    1040,   // 242
    745,    // 243
    952,    // 244
    805,    // 245
    1073,   // 246
    740,    // 247
    1013,   // 248
    805,    // 249
    1008,   // 250
    796,    // 251
    996,    // 252
    1057,   // 253
    11457,  // 254
    13504,  // 255
];

#[derive(Debug, Clone, Copy, Default)]
struct HuffNode {
    left: Option<usize>,
    right: Option<usize>,
    parent: Option<usize>,
    next: Option<usize>,
    prev: Option<usize>,
    /// Index into `HuffTree::node_ptrs`, modeling id Tech 3's `node_t **head`.
    head: Option<usize>,
    weight: u32,
    symbol: usize,
}

/// Adaptive Huffman tree implementing id Tech 3's `huff_t` (`Huff_Init`, `Huff_addRef`,
/// `Huff_offsetTransmit`, `Huff_offsetReceive`).
#[derive(Debug, Clone)]
pub struct HuffTree {
    nodes: Vec<HuffNode>,
    node_ptrs: Vec<Option<usize>>,
    free_ptrs: Vec<usize>,
    tree: usize,
    lhead: usize,
    loc: [Option<usize>; HMAX + 1],
}

impl Default for HuffTree {
    fn default() -> Self {
        Self::new()
    }
}

impl HuffTree {
    /// Initialize a fresh adaptive Huffman tree containing only the NYT node (`Huff_Init`).
    #[must_use]
    pub fn new() -> Self {
        let mut nodes = Vec::with_capacity(MAX_HUFF_NODES);
        nodes.push(HuffNode {
            left: None,
            right: None,
            parent: None,
            next: None,
            prev: None,
            head: None,
            weight: 0,
            symbol: NYT,
        });
        let mut loc = [None; HMAX + 1];
        loc[NYT] = Some(0);
        Self {
            nodes,
            node_ptrs: Vec::with_capacity(MAX_HUFF_NODES),
            free_ptrs: Vec::new(),
            tree: 0,
            lhead: 0,
            loc,
        }
    }

    /// Build the canonical pre-seeded Protocol 84 message Huffman tree (`MSG_initHuffman`).
    #[must_use]
    pub fn from_msg_hdata() -> Self {
        let mut tree = Self::new();
        for (sym, &count) in MSG_HDATA.iter().enumerate() {
            tree.add_ref_count(sym as u8, count);
        }
        tree
    }

    /// Equivalent to calling [`Self::add_ref`] `count` times for the same symbol `ch`,
    /// preserving the exact internal tree and weight-list topology.
    fn add_ref_count(&mut self, ch: u8, mut count: u32) {
        if count == 0 {
            return;
        }
        let sym = usize::from(ch);
        let leaf = match self.loc[sym] {
            Some(existing) => existing,
            None => {
                self.add_ref(ch);
                count -= 1;
                if count == 0 {
                    return;
                }
                self.loc[sym].expect("symbol was just inserted")
            }
        };

        // Fast path for the initial 3-node tree (`NYT <-> leaf <-> root`): after one real
        // `increment`, every pair of consecutive increments adds 2 to both `leaf` and `root`
        // while returning the doubly-linked list and `head` pointer slots to their exact state.
        if count >= 2
            && self.nodes.len() == 3
            && self.nodes[leaf].parent == Some(self.tree)
            && self.nodes[leaf].next == Some(self.tree)
            && self.nodes[self.tree].next.is_none()
            && self.nodes[self.tree].parent.is_none()
            && self.nodes[leaf].weight == self.nodes[self.tree].weight
        {
            self.increment(leaf);
            count -= 1;
            let even = count & !1;
            if even > 0 {
                self.nodes[leaf].weight += even;
                self.nodes[self.tree].weight += even;
                count -= even;
            }
        }

        let mut path = [0usize; MAX_HUFF_NODES];
        while count > 0 {
            let steps = self.fast_increment_steps(leaf, count, &mut path);
            if steps > 0 {
                let mut cur = leaf;
                loop {
                    self.nodes[cur].weight += steps;
                    match self.nodes[cur].parent {
                        Some(parent) => cur = parent,
                        None => break,
                    }
                }
                count -= steps;
            } else {
                self.increment(leaf);
                count -= 1;
            }
        }
    }

    /// Return the largest number of consecutive `increment(leaf)` calls (up to `limit`) that are
    /// guaranteed to perform zero tree swaps, zero list swaps, and zero head-group merges/splits
    /// along the entire root path.
    fn fast_increment_steps(
        &self,
        leaf: usize,
        limit: u32,
        path: &mut [usize; MAX_HUFF_NODES],
    ) -> u32 {
        let mut path_len = 0usize;
        let mut cur = leaf;
        loop {
            path[path_len] = cur;
            path_len += 1;
            match self.nodes[cur].parent {
                Some(parent) => cur = parent,
                None => break,
            }
        }

        let mut max_steps = limit;
        for (k, &n) in path[..path_len].iter().enumerate() {
            let node = &self.nodes[n];
            let w = node.weight;

            let Some(head_ptr) = node.head else {
                return 0;
            };
            if self.node_ptrs[head_ptr] != Some(n) {
                return 0;
            }

            if let Some(prev_idx) = node.prev
                && (self.nodes[prev_idx].weight >= w || Some(prev_idx) == node.parent)
            {
                return 0;
            }

            if let Some(next_idx) = node.next {
                let next_w = self.nodes[next_idx].weight;
                if next_w <= w {
                    return 0;
                }
                let gap = next_w - w;
                if gap < 2 {
                    return 0;
                }
                if !path[k + 1..path_len].contains(&next_idx) {
                    max_steps = max_steps.min(gap - 1);
                }
            }
        }

        max_steps
    }

    /// Update the tree after observing symbol `ch` (`Huff_addRef`).
    pub fn add_ref(&mut self, ch: u8) {
        let sym = usize::from(ch);
        if let Some(existing) = self.loc[sym] {
            self.increment(existing);
            return;
        }

        let tnode = self.alloc_node();
        let tnode2 = self.alloc_node();

        let lhead = self.lhead;

        // Insert internal node `tnode2` directly after `lhead` (NYT).
        self.nodes[tnode2].symbol = INTERNAL_NODE;
        self.nodes[tnode2].weight = 1;
        let old_next = self.nodes[lhead].next;
        self.nodes[tnode2].next = old_next;
        if let Some(next_idx) = old_next {
            self.nodes[next_idx].prev = Some(tnode2);
            if self.nodes[next_idx].weight == 1 {
                self.nodes[tnode2].head = self.nodes[next_idx].head;
            } else {
                let ptr = self.get_ppnode();
                self.node_ptrs[ptr] = Some(tnode2);
                self.nodes[tnode2].head = Some(ptr);
            }
        } else {
            let ptr = self.get_ppnode();
            self.node_ptrs[ptr] = Some(tnode2);
            self.nodes[tnode2].head = Some(ptr);
        }
        self.nodes[lhead].next = Some(tnode2);
        self.nodes[tnode2].prev = Some(lhead);

        // Insert leaf node `tnode` directly after `lhead` (before `tnode2`).
        self.nodes[tnode].symbol = sym;
        self.nodes[tnode].weight = 1;
        let after_lhead = self.nodes[lhead].next;
        self.nodes[tnode].next = after_lhead;
        if let Some(next_idx) = after_lhead {
            self.nodes[next_idx].prev = Some(tnode);
            if self.nodes[next_idx].weight == 1 {
                self.nodes[tnode].head = self.nodes[next_idx].head;
            } else {
                let ptr = self.get_ppnode();
                self.node_ptrs[ptr] = Some(tnode2);
                self.nodes[tnode].head = Some(ptr);
            }
        } else {
            let ptr = self.get_ppnode();
            self.node_ptrs[ptr] = Some(tnode);
            self.nodes[tnode].head = Some(ptr);
        }
        self.nodes[lhead].next = Some(tnode);
        self.nodes[tnode].prev = Some(lhead);
        self.nodes[tnode].left = None;
        self.nodes[tnode].right = None;

        // Splice `tnode2` into the tree where `lhead` (NYT) previously sat.
        let lhead_parent = self.nodes[lhead].parent;
        if let Some(par) = lhead_parent {
            if self.nodes[par].left == Some(lhead) {
                self.nodes[par].left = Some(tnode2);
            } else {
                self.nodes[par].right = Some(tnode2);
            }
        } else {
            self.tree = tnode2;
        }

        self.nodes[tnode2].right = Some(tnode);
        self.nodes[tnode2].left = Some(lhead);
        self.nodes[tnode2].parent = lhead_parent;
        self.nodes[lhead].parent = Some(tnode2);
        self.nodes[tnode].parent = Some(tnode2);

        self.loc[sym] = Some(tnode);

        if let Some(parent) = self.nodes[tnode2].parent {
            self.increment(parent);
        }
    }

    /// Transmit a pre-seeded symbol into `out` at bit cursor `*offset` (`Huff_offsetTransmit`).
    ///
    /// Returns `Err(NetError::BufferOverflow)` if the code would exceed `max_bits`.
    pub fn offset_transmit(
        &self,
        ch: u8,
        out: &mut [u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<(), NetError> {
        let node = self.loc[usize::from(ch)]
            .ok_or(NetError::Huffman("symbol missing from Huffman tree"))?;
        self.send_node(node, out, offset, max_bits)
    }

    /// Decode a symbol from `input` at bit cursor `*offset` (`Huff_offsetReceive`).
    ///
    /// Returns `Ok(None)` if decoding exceeds `max_bits` (setting `*offset = max_bits + 1` to
    /// match id Tech 3 overflow signaling).
    pub fn offset_receive(
        &self,
        input: &[u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<Option<u8>, NetError> {
        let mut node = self.tree;
        while self.nodes[node].symbol == INTERNAL_NODE {
            if *offset >= max_bits {
                *offset = max_bits + 1;
                return Ok(None);
            }
            let bit = get_bit(input, offset);
            let next = if bit != 0 {
                self.nodes[node].right
            } else {
                self.nodes[node].left
            };
            match next {
                Some(child) => node = child,
                None => return Err(NetError::Huffman("illegal Huffman tree traversal")),
            }
        }
        let sym = self.nodes[node].symbol;
        if sym >= HMAX {
            return Err(NetError::Huffman("unexpected NYT symbol in static receive"));
        }
        Ok(Some(sym as u8))
    }

    /// Transmit a symbol in dynamic adaptive mode (`Huff_transmit`): if unseen, emits the NYT
    /// prefix code followed by 8 raw MSB-first bits.
    fn transmit_adaptive(
        &self,
        sym: usize,
        out: &mut [u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<(), NetError> {
        if let Some(node) = self.loc[sym] {
            self.send_node(node, out, offset, max_bits)
        } else {
            let nyt_node =
                self.loc[NYT].ok_or(NetError::Huffman("NYT missing from Huffman tree"))?;
            self.send_node(nyt_node, out, offset, max_bits)?;
            for shift in (0..8).rev() {
                if *offset >= max_bits {
                    *offset = max_bits + 1;
                    return Err(NetError::BufferOverflow { max: max_bits >> 3 });
                }
                put_bit(((sym >> shift) & 1) as u8, out, offset);
            }
            Ok(())
        }
    }

    /// Decode a symbol (either `0..=255` or `NYT`) in dynamic adaptive mode (`Huff_Receive`).
    fn receive_adaptive(
        &self,
        input: &[u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<usize, NetError> {
        let mut node = self.tree;
        while self.nodes[node].symbol == INTERNAL_NODE {
            if *offset >= max_bits {
                return Err(NetError::UnexpectedEof("truncated adaptive Huffman stream"));
            }
            let bit = get_bit(input, offset);
            let next = if bit != 0 {
                self.nodes[node].right
            } else {
                self.nodes[node].left
            };
            match next {
                Some(child) => node = child,
                None => return Err(NetError::Huffman("illegal adaptive Huffman tree")),
            }
        }
        Ok(self.nodes[node].symbol)
    }

    /// Emit the root-to-leaf bit sequence for `leaf` (`send` in `qcommon/huffman.c`).
    fn send_node(
        &self,
        leaf: usize,
        out: &mut [u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<(), NetError> {
        let mut bits = [0u8; MAX_HUFF_NODES];
        let mut count = 0usize;
        let mut cur = leaf;
        while let Some(parent) = self.nodes[cur].parent {
            bits[count] = u8::from(self.nodes[parent].right == Some(cur));
            count += 1;
            cur = parent;
        }
        for &bit in bits[..count].iter().rev() {
            if *offset >= max_bits {
                *offset = max_bits + 1;
                return Err(NetError::BufferOverflow { max: max_bits >> 3 });
            }
            put_bit(bit, out, offset);
        }
        Ok(())
    }

    /// Return the root-to-leaf bit code of a byte symbol (useful for deterministic golden tests).
    #[must_use]
    pub fn symbol_code(&self, ch: u8) -> Option<Vec<u8>> {
        let mut cur = self.loc[usize::from(ch)]?;
        let mut bits = Vec::new();
        while let Some(parent) = self.nodes[cur].parent {
            bits.push(u8::from(self.nodes[parent].right == Some(cur)));
            cur = parent;
        }
        bits.reverse();
        Some(bits)
    }

    fn alloc_node(&mut self) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(HuffNode::default());
        idx
    }

    fn get_ppnode(&mut self) -> usize {
        if let Some(idx) = self.free_ptrs.pop() {
            idx
        } else {
            let idx = self.node_ptrs.len();
            self.node_ptrs.push(None);
            idx
        }
    }

    fn free_ppnode(&mut self, ptr: usize) {
        self.node_ptrs[ptr] = None;
        self.free_ptrs.push(ptr);
    }

    /// Swap two nodes' parent/child links in the tree, matching `swap()` in `qcommon/huffman.c`.
    fn swap(&mut self, node1: usize, node2: usize) {
        let par1 = self.nodes[node1].parent;
        let par2 = self.nodes[node2].parent;

        if let Some(p1) = par1 {
            if self.nodes[p1].left == Some(node1) {
                self.nodes[p1].left = Some(node2);
            } else {
                self.nodes[p1].right = Some(node2);
            }
        } else {
            self.tree = node2;
        }

        if let Some(p2) = par2 {
            if self.nodes[p2].left == Some(node2) {
                self.nodes[p2].left = Some(node1);
            } else {
                self.nodes[p2].right = Some(node1);
            }
        } else {
            self.tree = node1;
        }

        self.nodes[node1].parent = par2;
        self.nodes[node2].parent = par1;
    }

    /// Swap two nodes in the weight-ordered doubly-linked list (`swaplist()` in `qcommon/huffman.c`).
    fn swaplist(&mut self, node1: usize, node2: usize) {
        let next1 = self.nodes[node1].next;
        self.nodes[node1].next = self.nodes[node2].next;
        self.nodes[node2].next = next1;

        let prev1 = self.nodes[node1].prev;
        self.nodes[node1].prev = self.nodes[node2].prev;
        self.nodes[node2].prev = prev1;

        if self.nodes[node1].next == Some(node1) {
            self.nodes[node1].next = Some(node2);
        }
        if self.nodes[node2].next == Some(node2) {
            self.nodes[node2].next = Some(node1);
        }
        if let Some(n1) = self.nodes[node1].next {
            self.nodes[n1].prev = Some(node1);
        }
        if let Some(n2) = self.nodes[node2].next {
            self.nodes[n2].prev = Some(node2);
        }
        if let Some(p1) = self.nodes[node1].prev {
            self.nodes[p1].next = Some(node1);
        }
        if let Some(p2) = self.nodes[node2].prev {
            self.nodes[p2].next = Some(node2);
        }
    }

    /// Increment `node`'s weight and rebalance up to the root (`increment()` in `qcommon/huffman.c`).
    fn increment(&mut self, start: usize) {
        let mut stack = [(0u16, 0u16); MAX_HUFF_NODES];
        let mut depth = 0usize;
        let mut node = start;

        loop {
            let weight = self.nodes[node].weight;
            if let Some(next_idx) = self.nodes[node].next
                && self.nodes[next_idx].weight == weight
                && let Some(head_ptr) = self.nodes[node].head
                && let Some(lnode) = self.node_ptrs[head_ptr]
            {
                if Some(lnode) != self.nodes[node].parent {
                    self.swap(lnode, node);
                }
                self.swaplist(lnode, node);
            }

            if let Some(head_ptr) = self.nodes[node].head {
                if let Some(prev_idx) = self.nodes[node].prev
                    && self.nodes[prev_idx].weight == weight
                {
                    self.node_ptrs[head_ptr] = Some(prev_idx);
                } else {
                    self.node_ptrs[head_ptr] = None;
                    self.free_ppnode(head_ptr);
                }
            }

            self.nodes[node].weight += 1;
            let new_weight = self.nodes[node].weight;

            if let Some(next_idx) = self.nodes[node].next
                && self.nodes[next_idx].weight == new_weight
            {
                self.nodes[node].head = self.nodes[next_idx].head;
            } else {
                let ptr = self.get_ppnode();
                self.node_ptrs[ptr] = Some(node);
                self.nodes[node].head = Some(ptr);
            }

            if let Some(parent) = self.nodes[node].parent {
                stack[depth] = (node as u16, parent as u16);
                depth += 1;
                node = parent;
            } else {
                break;
            }
        }

        while depth > 0 {
            depth -= 1;
            let child = usize::from(stack[depth].0);
            let parent = usize::from(stack[depth].1);
            if self.nodes[child].prev == Some(parent) {
                self.swaplist(child, parent);
                if let Some(head_ptr) = self.nodes[child].head
                    && self.node_ptrs[head_ptr] == Some(child)
                {
                    self.node_ptrs[head_ptr] = Some(parent);
                }
            }
        }
    }
}

/// Write a single bit LSB-first into `out` at bit position `*offset` (`Huff_putBit`).
#[inline]
pub fn put_bit(bit: u8, out: &mut [u8], offset: &mut usize) {
    let byte_idx = *offset >> 3;
    let bit_idx = *offset & 7;
    if bit_idx == 0 {
        out[byte_idx] = 0;
    }
    out[byte_idx] |= (bit & 1) << bit_idx;
    *offset += 1;
}

/// Read a single bit LSB-first from `input` at bit position `*offset` (`Huff_getBit`).
#[inline]
pub fn get_bit(input: &[u8], offset: &mut usize) -> u8 {
    let byte_idx = *offset >> 3;
    let bit_idx = *offset & 7;
    let bit = (input[byte_idx] >> bit_idx) & 1;
    *offset += 1;
    bit
}

/// Shared lazily-initialized canonical Protocol 84 [`HuffTree`] (`msgHuff` from `MSG_initHuffman`).
#[must_use]
pub fn msg_huffman() -> &'static HuffTree {
    static MSG_HUFF: OnceLock<HuffTree> = OnceLock::new();
    MSG_HUFF.get_or_init(HuffTree::from_msg_hdata)
}

/// Root lookup table bit width for [`StaticHuffCodec`] decoding (`9` bits = 512 entries).
const DECODE_LUT_BITS: usize = 9;
const DECODE_LUT_SIZE: usize = 1 << DECODE_LUT_BITS;
const DECODE_LUT_MASK: u16 = (DECODE_LUT_SIZE as u16) - 1;
/// High bit marking a leaf symbol inside [`StaticHuffCodec::children`].
const LEAF_FLAG: u16 = 0x8000;
/// Sentinel marking a missing/illegal child link in [`StaticHuffCodec`].
const INVALID_NODE: u16 = 0xFFFF;

/// Pre-baked static Huffman encoder/decoder tables compiled from a fixed [`HuffTree`] (such as
/// [`msg_huffman`]).
///
/// - Encoding uses a direct 256-entry `(lsb_first_bits, bit_len)` table (zero stack array, zero
///   parent-pointer chasing).
/// - Decoding uses a 9-bit root lookup table (`512` entries, resolving >95% of symbols in a
///   single table hit) with a compact `[u16; 2]` child-table fallback (~2 KiB total, L1-resident)
///   for codes longer than 9 bits.
#[derive(Debug, Clone)]
pub struct StaticHuffCodec {
    encode: [(u32, u8); HMAX],
    /// `(value, bit_len)`:
    /// - `bit_len > 0`: decoded leaf symbol `value` (0..=255, or `NYT = 256`) of length `bit_len`.
    /// - `bit_len == 0`: internal node index `value` in [`Self::children`] after consuming 9 bits
    ///   (or [`INVALID_NODE`] on an illegal prefix).
    decode_lut: [(u16, u8); DECODE_LUT_SIZE],
    /// Compact internal-node child links `[left, right]`:
    /// - `entry & LEAF_FLAG != 0` => leaf symbol `entry & !LEAF_FLAG`.
    /// - `entry == INVALID_NODE` => missing child.
    /// - otherwise => child internal node index in `self.children`.
    children: Box<[[u16; 2]]>,
}

impl StaticHuffCodec {
    /// Bake static lookup tables from a pre-seeded [`HuffTree`].
    #[must_use]
    pub fn from_tree(tree: &HuffTree) -> Self {
        let mut encode = [(0u32, 0u8); HMAX];
        for (sym, slot) in encode.iter_mut().enumerate() {
            if let Some(code) = tree.symbol_code(sym as u8) {
                assert!(
                    code.len() <= 32,
                    "static Huffman code length {} exceeds 32 bits for symbol {sym}",
                    code.len()
                );
                let mut bits = 0u32;
                for (i, &bit) in code.iter().enumerate() {
                    bits |= u32::from(bit & 1) << i;
                }
                *slot = (bits, code.len() as u8);
            }
        }

        // Assign compact indices `0..num_internal` to every internal node in `tree`.
        let mut remap = vec![INVALID_NODE; tree.nodes.len()];
        let mut internal_orig = Vec::new();
        for (idx, node) in tree.nodes.iter().enumerate() {
            if node.symbol == INTERNAL_NODE {
                let compact = internal_orig.len();
                assert!(compact < usize::from(LEAF_FLAG));
                remap[idx] = compact as u16;
                internal_orig.push(idx);
            }
        }

        let mut children = Vec::with_capacity(internal_orig.len());
        for &orig_idx in &internal_orig {
            let node = &tree.nodes[orig_idx];
            let map_child = |child: Option<usize>| -> u16 {
                let Some(c) = child else {
                    return INVALID_NODE;
                };
                let sym = tree.nodes[c].symbol;
                if sym == INTERNAL_NODE {
                    remap[c]
                } else {
                    LEAF_FLAG | (sym as u16)
                }
            };
            children.push([map_child(node.left), map_child(node.right)]);
        }

        // Populate the 9-bit root lookup table.
        let mut decode_lut = [(INVALID_NODE, 0u8); DECODE_LUT_SIZE];
        for (pattern, entry) in decode_lut.iter_mut().enumerate() {
            let mut cur = tree.tree;
            let mut resolved = false;
            for step in 0..DECODE_LUT_BITS {
                let sym = tree.nodes[cur].symbol;
                if sym != INTERNAL_NODE {
                    *entry = (sym as u16, step as u8);
                    resolved = true;
                    break;
                }
                let bit = (pattern >> step) & 1;
                let next = if bit != 0 {
                    tree.nodes[cur].right
                } else {
                    tree.nodes[cur].left
                };
                match next {
                    Some(child) => cur = child,
                    None => {
                        *entry = (INVALID_NODE, 0);
                        resolved = true;
                        break;
                    }
                }
            }
            if !resolved {
                let sym = tree.nodes[cur].symbol;
                if sym != INTERNAL_NODE {
                    *entry = (sym as u16, DECODE_LUT_BITS as u8);
                } else {
                    *entry = (remap[cur], 0);
                }
            }
        }

        Self {
            encode,
            decode_lut,
            children: children.into_boxed_slice(),
        }
    }

    /// Transmit symbol `ch` into `out` at bit cursor `*offset`, producing bit-for-bit identical
    /// output to [`HuffTree::offset_transmit`].
    #[inline]
    pub fn offset_transmit(
        &self,
        ch: u8,
        out: &mut [u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<(), NetError> {
        let (code_bits, bit_len) = self.encode[usize::from(ch)];
        let len = usize::from(bit_len);
        if len == 0 {
            return Err(NetError::Huffman("symbol missing from Huffman tree"));
        }

        let pos = *offset;
        let end = pos + len;
        if end > max_bits {
            *offset = max_bits + 1;
            return Err(NetError::BufferOverflow { max: max_bits >> 3 });
        }

        let byte_idx = pos >> 3;
        let bit_idx = pos & 7;
        let shifted = u64::from(code_bits) << bit_idx;
        let total_bits = bit_idx + len;

        // First byte: overwrite if starting at bit 0 (zeroing stale upper bits), else OR.
        if bit_idx == 0 {
            out[byte_idx] = shifted as u8;
        } else {
            out[byte_idx] |= shifted as u8;
        }

        // Subsequent bytes always begin at bit 0, so overwrite cleanly.
        let mut shift = 8usize;
        let mut idx = byte_idx + 1;
        while shift < total_bits {
            out[idx] = (shifted >> shift) as u8;
            shift += 8;
            idx += 1;
        }

        *offset = end;
        Ok(())
    }

    /// Decode a symbol from `input` at bit cursor `*offset`, producing bit-for-bit identical
    /// results and overflow signaling to [`HuffTree::offset_receive`].
    #[inline]
    pub fn offset_receive(
        &self,
        input: &[u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<Option<u8>, NetError> {
        let pos = *offset;
        if pos >= max_bits {
            *offset = max_bits + 1;
            return Ok(None);
        }
        let rem = max_bits - pos;

        // 9 bits starting at any `bit_idx` in `0..=7` always fit within 2 consecutive bytes.
        let byte_idx = pos >> 3;
        let bit_idx = pos & 7;
        let b0 = u16::from(input[byte_idx]);
        let b1 = if byte_idx + 1 < input.len() {
            u16::from(input[byte_idx + 1])
        } else {
            0
        };
        let peek = ((b0 | (b1 << 8)) >> bit_idx) & DECODE_LUT_MASK;
        let (val, len) = self.decode_lut[usize::from(peek)];

        if len > 0 {
            let bit_len = usize::from(len);
            if bit_len > rem {
                *offset = max_bits + 1;
                return Ok(None);
            }
            *offset = pos + bit_len;
            let sym = usize::from(val);
            if sym >= HMAX {
                return Err(NetError::Huffman("unexpected NYT symbol in static receive"));
            }
            return Ok(Some(sym as u8));
        }

        if val == INVALID_NODE {
            return Err(NetError::Huffman("illegal Huffman tree traversal"));
        }
        if rem <= DECODE_LUT_BITS {
            *offset = max_bits + 1;
            return Ok(None);
        }

        *offset = pos + DECODE_LUT_BITS;
        let mut cur = usize::from(val);
        loop {
            if *offset >= max_bits {
                *offset = max_bits + 1;
                return Ok(None);
            }
            let bit = usize::from(get_bit(input, offset));
            let next = self.children[cur][bit];
            if next == INVALID_NODE {
                return Err(NetError::Huffman("illegal Huffman tree traversal"));
            }
            if (next & LEAF_FLAG) != 0 {
                let sym = usize::from(next & !LEAF_FLAG);
                if sym >= HMAX {
                    return Err(NetError::Huffman("unexpected NYT symbol in static receive"));
                }
                return Ok(Some(sym as u8));
            }
            cur = usize::from(next);
        }
    }
}

/// Shared lazily-initialized baked static Protocol 84 [`StaticHuffCodec`] built from
/// [`msg_huffman`].
#[must_use]
pub fn msg_huffman_codec() -> &'static StaticHuffCodec {
    static MSG_HUFF_CODEC: OnceLock<StaticHuffCodec> = OnceLock::new();
    MSG_HUFF_CODEC.get_or_init(|| StaticHuffCodec::from_tree(msg_huffman()))
}

/// Dynamically compress a byte slice using id Tech 3 `Huff_Compress` framing (2-byte big-endian
/// uncompressed length followed by adaptive Huffman bitstream starting at bit 16).
///
/// Used by Protocol 84 OOB `connect` packets for bytes after `"\xff\xff\xff\xffconnect "`.
pub fn compress_slice(input: &[u8]) -> Result<Vec<u8>, NetError> {
    let size = input.len();
    if size == 0 {
        return Ok(Vec::new());
    }
    if size > u16::MAX as usize {
        return Err(NetError::BufferOverflow {
            max: u16::MAX as usize,
        });
    }

    // Adaptive Huffman can expand well past 2 bytes per input byte: an NYT escape costs the NYT
    // path plus 8 raw bits, and skewed weights deepen the tree. Start from the typical-case
    // buffer and re-encode into a larger one on overflow, up to the hard bound where every
    // symbol takes a maximal-depth path (a tree of at most `2 * (HMAX + 1)` nodes) plus 8 bits.
    let worst_case = size.saturating_mul(COMPRESS_WORST_BYTES_PER_SYMBOL) + 16;
    let mut capacity = (size.saturating_mul(2) + 16).min(worst_case);
    loop {
        match compress_into(input, capacity) {
            Err(NetError::BufferOverflow { .. }) if capacity < worst_case => {
                capacity = capacity.saturating_mul(2).min(worst_case);
            }
            result => return result,
        }
    }
}

/// Upper bound on adaptive-Huffman output bytes per input symbol (max tree depth + 8 raw bits).
const COMPRESS_WORST_BYTES_PER_SYMBOL: usize = (2 * (HMAX + 1) + 8).div_ceil(8);

/// Encode `input` into a `capacity`-byte `Huff_Compress` buffer, failing with
/// [`NetError::BufferOverflow`] if it does not fit.
fn compress_into(input: &[u8], capacity: usize) -> Result<Vec<u8>, NetError> {
    let size = input.len();
    let mut huff = HuffTree::new();
    let mut seq = vec![0u8; capacity];
    seq[0] = ((size >> 8) & 0xff) as u8;
    seq[1] = (size & 0xff) as u8;

    let max_bits = seq.len() << 3;
    let mut bloc = 16usize;

    for &ch in input {
        huff.transmit_adaptive(usize::from(ch), &mut seq, &mut bloc, max_bits)?;
        huff.add_ref(ch);
    }

    // Matches `bloc += 8; cursize = (bloc >> 3)` in `qcommon/huffman.c`.
    bloc += 8;
    seq.resize(bloc >> 3, 0);
    Ok(seq)
}

/// Dynamically decompress a byte slice produced by id Tech 3 `Huff_Compress` (`Huff_Decompress`).
pub fn decompress_slice(input: &[u8], max_output: usize) -> Result<Vec<u8>, NetError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    if input.len() < 2 {
        return Err(NetError::UnexpectedEof(
            "compressed Huffman buffer shorter than 2-byte header",
        ));
    }

    let cch = ((usize::from(input[0]) << 8) | usize::from(input[1])).min(max_output);
    let mut huff = HuffTree::new();
    let mut out = Vec::with_capacity(cch);
    let max_bits = input.len() << 3;
    let mut bloc = 16usize;

    for _ in 0..cch {
        if (bloc >> 3) >= input.len() {
            out.push(0);
            break;
        }
        let mut sym = huff.receive_adaptive(input, &mut bloc, max_bits)?;
        if sym == NYT {
            sym = 0;
            for _ in 0..8 {
                if bloc >= max_bits {
                    return Err(NetError::UnexpectedEof("truncated NYT raw byte"));
                }
                sym = (sym << 1) | usize::from(get_bit(input, &mut bloc));
            }
        }
        let ch = sym as u8;
        out.push(ch);
        huff.add_ref(ch);
    }

    Ok(out)
}

/// Compress `buf[offset..]` in place (`Huff_Compress(&mbuf, offset)`).
pub fn compress_at_offset(buf: &[u8], offset: usize) -> Result<Vec<u8>, NetError> {
    if offset >= buf.len() {
        return Ok(buf.to_vec());
    }
    let compressed = compress_slice(&buf[offset..])?;
    let mut out = Vec::with_capacity(offset + compressed.len());
    out.extend_from_slice(&buf[..offset]);
    out.extend_from_slice(&compressed);
    Ok(out)
}

/// Decompress `buf[offset..]` in place (`Huff_Decompress(&mbuf, offset)`).
pub fn decompress_at_offset(
    buf: &[u8],
    offset: usize,
    max_total_len: usize,
) -> Result<Vec<u8>, NetError> {
    if offset >= buf.len() {
        return Ok(buf.to_vec());
    }
    let max_out = max_total_len.saturating_sub(offset);
    let decompressed = decompress_slice(&buf[offset..], max_out)?;
    let mut out = Vec::with_capacity(offset + decompressed.len());
    out.extend_from_slice(&buf[..offset]);
    out.extend_from_slice(&decompressed);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compress_slice_handles_high_entropy_and_skewed_inputs() {
        // Regression for #177: these used to overflow the fixed `2 * len + 16` buffer.
        let mut inputs: Vec<Vec<u8>> = vec![(0u8..=255).collect(), (0u8..=255).rev().collect()];
        let mut state = 0x1234_5678u32;
        let random: Vec<u8> = (0..4096)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        inputs.push(random);
        // Skewed: one dominant symbol, then every other symbol once.
        let mut skewed = vec![b'a'; 2000];
        skewed.extend(0u8..=255);
        inputs.push(skewed);
        for input in inputs {
            let compressed = compress_slice(&input).unwrap();
            let restored = decompress_slice(&compressed, input.len()).unwrap();
            assert_eq!(restored, input);
        }
    }

    #[test]
    fn msg_huffman_tree_encodes_all_256_symbols_and_roundtrips() {
        let huff = msg_huffman();
        let mut buf = vec![0u8; 1024];
        let mut write_bit = 0usize;
        let max_bits = buf.len() << 3;
        for b in 0u8..=255 {
            huff.offset_transmit(b, &mut buf, &mut write_bit, max_bits)
                .unwrap();
        }
        let mut read_bit = 0usize;
        for expected in 0u8..=255 {
            let got = huff
                .offset_receive(&buf, &mut read_bit, write_bit)
                .unwrap()
                .unwrap();
            assert_eq!(got, expected);
        }
        assert_eq!(read_bit, write_bit);
    }

    #[test]
    fn msg_huffman_codes_match_reference_tree_shape() {
        // Root-to-leaf codes of ET:Legacy `MSG_initHuffman` (full table and provenance in
        // `tests/wire_vectors.rs`): byte 0 (weight 250315) is the only 2-bit code, rare byte 247
        // (weight 740) shares the deepest level with the NYT escape.
        let huff = msg_huffman();
        let code = |sym: u8| huff.symbol_code(sym).unwrap();
        assert_eq!(code(0), [0, 1]);
        assert_eq!(code(1), [1, 1, 0, 1, 1]);
        assert_eq!(code(255), [0, 0, 1, 0, 0, 1]);
        assert_eq!(code(247), [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1]);
        let mut by_len = [0usize; 12];
        for sym in 0..=255u8 {
            by_len[code(sym).len()] += 1;
        }
        assert_eq!(by_len, [0, 0, 1, 0, 0, 2, 7, 24, 43, 49, 129, 1]);
    }

    #[test]
    fn adaptive_compress_decompress_roundtrip_connect_payload() {
        let plain =
            br#""\challenge\123456789\qport\27961\protocol\84\name\ETGold\rate\25000\snaps\20""#;
        let compressed = compress_slice(plain).unwrap();
        // Big-endian length header matches uncompressed length.
        assert_eq!(
            u16::from_be_bytes([compressed[0], compressed[1]]) as usize,
            plain.len()
        );
        let decompressed = decompress_slice(&compressed, 4096).unwrap();
        assert_eq!(decompressed, plain);
    }

    #[test]
    fn compress_at_offset_12_preserves_connect_prefix() {
        let mut packet = Vec::new();
        packet.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        packet.extend_from_slice(b"connect ");
        packet.extend_from_slice(br#""\protocol\84\qport\1234\challenge\42""#);

        let compressed = compress_at_offset(&packet, 12).unwrap();
        assert_eq!(&compressed[..12], b"\xff\xff\xff\xffconnect ");
        let restored = decompress_at_offset(&compressed, 12, 4096).unwrap();
        assert_eq!(restored, packet);
    }

    #[test]
    fn static_huff_codec_is_bit_exact_with_huff_tree_for_all_256_symbols() {
        let tree = HuffTree::from_msg_hdata();
        let codec = msg_huffman_codec();

        // 1. Verify every single symbol `0..=255` at every starting bit alignment `0..8`.
        for align in 0..8usize {
            for sym in 0u8..=255 {
                // Pre-fill buffers with 0xFF so stale-bit bugs would surface immediately.
                let mut tree_buf = [0xFFu8; 8];
                let mut codec_buf = [0xFFu8; 8];
                let mut tree_off = 0usize;
                let mut codec_off = 0usize;
                let max_bits = tree_buf.len() << 3;
                for i in 0..align {
                    let b = (i & 1) as u8;
                    put_bit(b, &mut tree_buf, &mut tree_off);
                    put_bit(b, &mut codec_buf, &mut codec_off);
                }
                tree.offset_transmit(sym, &mut tree_buf, &mut tree_off, max_bits)
                    .unwrap();
                codec
                    .offset_transmit(sym, &mut codec_buf, &mut codec_off, max_bits)
                    .unwrap();
                assert_eq!(
                    codec_off, tree_off,
                    "bit len mismatch for sym={sym} align={align}"
                );
                let used_bytes = codec_off.div_ceil(8);
                assert_eq!(
                    &codec_buf[..used_bytes],
                    &tree_buf[..used_bytes],
                    "encoded bytes mismatch for sym={sym} align={align}"
                );

                // Decode back from the encoded stream and compare cursor + symbol.
                let mut tree_read = align;
                let mut codec_read = align;
                let got_tree = tree
                    .offset_receive(&tree_buf, &mut tree_read, tree_off)
                    .unwrap();
                let got_codec = codec
                    .offset_receive(&codec_buf, &mut codec_read, codec_off)
                    .unwrap();
                assert_eq!(got_codec, Some(sym));
                assert_eq!(got_codec, got_tree);
                assert_eq!(codec_read, tree_read);
                assert_eq!(codec_read, codec_off);

                // Verify truncated EOF behavior matches `HuffTree::offset_receive` for every
                // shorter `max_bits` cut inside this symbol's code.
                for cut in align..codec_off {
                    let mut tr = align;
                    let mut cr = align;
                    let rt = tree.offset_receive(&tree_buf, &mut tr, cut).unwrap();
                    let rc = codec.offset_receive(&codec_buf, &mut cr, cut).unwrap();
                    assert_eq!(rc, rt, "EOF mismatch for sym={sym} align={align} cut={cut}");
                    assert_eq!(
                        cr, tr,
                        "EOF cursor mismatch for sym={sym} align={align} cut={cut}"
                    );
                }
            }
        }

        // 2. Multi-byte pseudorandom stream covering all 256 symbols (including >9-bit codes).
        let mut payload = Vec::with_capacity(2048);
        let mut x: u32 = 0x1234_5678;
        for i in 0..2048u32 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let sym = if i < 256 { i as u8 } else { (x >> 24) as u8 };
            payload.push(sym);
        }

        let mut tree_enc = vec![0xAAu8; 4096];
        let mut codec_enc = vec![0x55u8; 4096];
        let mut tree_bit = 0usize;
        let mut codec_bit = 0usize;
        let max_bits = tree_enc.len() << 3;

        for &b in &payload {
            tree.offset_transmit(b, &mut tree_enc, &mut tree_bit, max_bits)
                .unwrap();
            codec
                .offset_transmit(b, &mut codec_enc, &mut codec_bit, max_bits)
                .unwrap();
        }
        assert_eq!(codec_bit, tree_bit);
        let used = codec_bit.div_ceil(8);
        assert_eq!(&codec_enc[..used], &tree_enc[..used]);

        let mut dec_bit = 0usize;
        for &expected in &payload {
            let got = codec
                .offset_receive(&codec_enc, &mut dec_bit, codec_bit)
                .unwrap()
                .unwrap();
            assert_eq!(got, expected);
        }
        assert_eq!(dec_bit, codec_bit);
    }

    #[test]
    fn add_ref_count_matches_repeated_add_ref_bit_for_bit() {
        let counts: &[(u8, u32)] = &[
            (0, 503),
            (1, 137),
            (2, 1),
            (3, 2),
            (4, 3),
            (5, 4),
            (6, 137),
            (7, 250),
            (8, 12),
            (9, 13),
            (10, 14),
            (255, 600),
            (42, 77),
            (0, 19),
            (6, 5),
        ];
        let mut slow = HuffTree::new();
        let mut fast = HuffTree::new();
        for &(sym, count) in counts {
            for _ in 0..count {
                slow.add_ref(sym);
            }
            fast.add_ref_count(sym, count);
            assert_eq!(fast.tree, slow.tree);
            assert_eq!(fast.lhead, slow.lhead);
            assert_eq!(fast.loc, slow.loc);
            assert_eq!(fast.node_ptrs, slow.node_ptrs);
            assert_eq!(fast.free_ptrs, slow.free_ptrs);
            assert_eq!(fast.nodes.len(), slow.nodes.len());
            for (f, s) in fast.nodes.iter().zip(&slow.nodes) {
                assert_eq!(
                    (
                        f.left, f.right, f.parent, f.next, f.prev, f.head, f.weight, f.symbol
                    ),
                    (
                        s.left, s.right, s.parent, s.next, s.prev, s.head, s.weight, s.symbol
                    ),
                );
            }
        }
        for sym in 0u8..=255 {
            assert_eq!(fast.symbol_code(sym), slow.symbol_code(sym));
        }
    }
}
