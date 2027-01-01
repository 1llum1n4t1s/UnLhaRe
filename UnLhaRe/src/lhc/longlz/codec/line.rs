//! method 4（frame revision 7、archive revision 18）の「行の中の位置」の文脈。
//!
//! 制御記号（is_match・is_rep・g0〜g2・rep0_long・near_flag・len・rep_len・距離 slot）の確率を、行の中の位置の
//! 文脈 `lc`（0..80）ごとに持つ。literal・pos_special・align・近傍の sel/sign/gap は method 3 と同じ文脈で、
//! 記号の並びも method 3 と同じ（文脈だけが違う）。符号器（`LineEnc`）と復号器（`decode_segment` の `LINE`）は
//! 同じ `LineCtx` を同じ規則で進める。
//!
//! `lc` = min(空白の数, 15) × 5 + 直前 byte の種類（数字・英字・空白とタブ・CR と LF・その他）。
//! 空白の数は、segment の中で直前の LF より後にある空白（0x20）の数。segment の先頭は「直前が LF」とみなす。

use super::{
    Coder, END_POS_MODEL, LenModel, Model, NearCode, POS_STATES, PROB_INIT, RangeEnc, STATES,
    lit_base, pos_slot, wide_row,
};

/// 空白の数の上限（`lc` の計算に使う）。
pub const LINE_WS_MAX: usize = 15;
/// 直前 byte の種類の数。
const LINE_CLASSES: usize = 5;
/// 文脈の数。
pub const LINE_CTX: usize = (LINE_WS_MAX + 1) * LINE_CLASSES;

/// 直前 byte の種類（数字・英字・空白とタブ・CR と LF・その他）。
const fn class_table() -> [u8; 256] {
    let mut t = [4u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        t[i] = match b {
            b'0'..=b'9' => 0,
            b'A'..=b'Z' | b'a'..=b'z' => 1,
            b' ' | b'\t' => 2,
            b'\r' | b'\n' => 3,
            _ => 4,
        };
        i += 1;
    }
    t
}

static CLASS: [u8; 256] = class_table();

/// 行の中の位置（符号器と復号器が同じ規則で進める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCtx {
    /// 直前の LF より後にある空白の数（15 で止める）。
    ws: u8,
    /// 直前の byte。
    prev: u8,
}

impl LineCtx {
    /// segment の先頭（直前が LF）。
    pub const START: Self = Self { ws: 0, prev: b'\n' };

    #[inline(always)]
    pub fn lc(self) -> usize {
        self.ws as usize * LINE_CLASSES + CLASS[self.prev as usize] as usize
    }

    /// 復号器用：literal・short rep の 1 byte `b` を読み進める（`advance` と結果は同じ。タブは数えない）。
    #[inline(always)]
    pub fn push1(&mut self, b: u8) {
        self.ws = if b == b'\n' {
            0
        } else {
            (self.ws + u8::from(b == b' ')).min(LINE_WS_MAX as u8)
        };
        self.prev = b;
    }

    /// 復号器用：出力 `buf` の末尾 `newlen`（1 以上）byte を読み進める。`advance` と結果は同じ（タブは数えない）。
    /// 一致の写しは長さが記号ごとに違い、byte ごとの分岐は予測を外して復号を遅くするので、16 byte ずつ語で
    /// 分岐なしに調べる（`buf` の前の byte は新しい範囲の外として落とす）。
    #[inline(always)]
    pub fn advance_tail(&mut self, buf: &[u8], newlen: usize) {
        let end = buf.len();
        debug_assert!(newlen >= 1 && newlen <= end);
        let last = buf[end - 1];
        if newlen == 1 {
            // literal・short rep：1 byte だけ。
            self.ws = if last == b'\n' {
                0
            } else if last == b' ' {
                (self.ws + 1).min(LINE_WS_MAX as u8)
            } else {
                self.ws
            };
            self.prev = last;
            return;
        }
        if end >= 16 && newlen <= 16 {
            // 短い一致：末尾 16 byte の語を分岐なしに調べる。
            let (k1, c) = chunk16(buf, end, newlen);
            let keep = usize::from(k1 == 0);
            self.ws = (self.ws as usize * keep + c).min(LINE_WS_MAX) as u8;
            self.prev = last;
            return;
        }
        let mut n = 0usize;
        let mut found = false;
        let mut left = newlen;
        let mut e = end;
        loop {
            if e < 16 {
                // segment の先頭近くだけ（16 byte 読めない）。
                let (c, f) = scan_back(&buf[e - left..e]);
                n += c;
                found = f;
                break;
            }
            let take = left.min(16);
            // 末尾 `take` byte の中の、最後の LF を含む byte 数（LF がなければ 0）と、LF より後ろの空白の数。
            let (k1, c) = chunk16(buf, e, take);
            n += c;
            if k1 != 0 {
                found = true;
                break;
            }
            left -= take;
            e -= take;
            if left == 0 {
                break;
            }
        }
        let base = if found { 0 } else { self.ws as usize };
        self.ws = (base + n).min(LINE_WS_MAX) as u8;
        self.prev = last;
    }

    /// 出力した byte 列 `bytes` を読み進める。一致の写し先は、後ろから LF を探し、その後ろの空白を数える。
    /// 連結した列を一度に進めても、分けて順に進めても同じ結果になる。
    #[inline(always)]
    pub fn advance(&mut self, bytes: &[u8]) {
        let Some(&last) = bytes.last() else { return };
        if bytes.len() == 1 {
            // literal・short rep（1 byte）の経路：LF の探索と数え上げを省く。
            self.ws = if last == b'\n' {
                0
            } else if last == b' ' {
                (self.ws + 1).min(LINE_WS_MAX as u8)
            } else {
                self.ws
            };
            self.prev = last;
            return;
        }
        // 後ろから 1 回だけ読み、LF の手前（なければ先頭）までの空白を数える。
        let (n, found) = scan_back(bytes);
        let base = if found { 0 } else { self.ws as usize };
        self.ws = (base + n).min(LINE_WS_MAX) as u8;
        self.prev = last;
    }
}

const ONES: u64 = 0x0101_0101_0101_0101;
const LOW7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
#[cfg(any(test, not(target_arch = "x86_64")))]
const ONES16: u128 = 0x0101_0101_0101_0101_0101_0101_0101_0101;
#[cfg(any(test, not(target_arch = "x86_64")))]
const LOW7_16: u128 = 0x7f7f_7f7f_7f7f_7f7f_7f7f_7f7f_7f7f_7f7f;

/// 16 byte の語 `w` の中で `b` に等しい byte の位置に 0x80 を立てる（誤検出なし）。
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline(always)]
fn eq_mask16(w: u128, b: u8) -> u128 {
    let x = w ^ ONES16.wrapping_mul(b as u128);
    !(((x & LOW7_16) + LOW7_16) | x | LOW7_16)
}

/// 立っている 0x80 の数（0..=16）。
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline(always)]
fn count_marks16(m: u128) -> usize {
    let x = m >> 7;
    let sum = (x as u64).wrapping_add((x >> 64) as u64);
    (sum.wrapping_mul(ONES) >> 56) as usize
}

/// 16bit の値の中の 1 の数（表引き。popcnt 命令が無い対象でも分岐なしで済ませる）。
#[cfg(target_arch = "x86_64")]
static POP8: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        t[i] = (i as u32).count_ones() as u8;
        i += 1;
    }
    t
};

/// `buf[e-16..e]` のうち後ろの `take`（1..=16）byte を調べ、最後の LF を含む byte 数 `k1`（LF がなければ 0）と、
/// その LF より後ろにある空白の数を返す。語（SSE2 の 16 byte）で分岐なしに調べる。前提：`16 <= e <= buf.len()`。
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn chunk16(buf: &[u8], e: usize, take: usize) -> (usize, usize) {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
    };
    assert!(e >= 16 && e <= buf.len() && take <= 16);
    // SAFETY: 上の assert で buf[e-16..e] が範囲内。loadu は整列を要しない。SSE2 は x86_64 の基本機能。
    let (lf, sp) = unsafe {
        let v = _mm_loadu_si128(buf.as_ptr().add(e - 16).cast::<__m128i>());
        (
            _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_set1_epi8(b'\n' as i8))) as u32,
            _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_set1_epi8(b' ' as i8))) as u32,
        )
    };
    let valid = (0xffffu32 << (16 - take)) & 0xffff;
    let (lf, sp) = (lf & valid, sp & valid);
    let k1 = 32 - lf.leading_zeros();
    let after = sp >> k1;
    (
        k1 as usize,
        POP8[(after & 0xff) as usize] as usize + POP8[(after >> 8) as usize] as usize,
    )
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn chunk16(buf: &[u8], e: usize, take: usize) -> (usize, usize) {
    chunk16_wide(buf, e, take)
}

/// `chunk16` の汎用版（SSE2 の無い対象）。128bit の整数で同じ結果を返す（x86_64 では試験で SSE2 版と照合する）。
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline(always)]
fn chunk16_wide(buf: &[u8], e: usize, take: usize) -> (usize, usize) {
    if take == 0 {
        return (0, 0);
    }
    let mut w16 = [0u8; 16];
    w16.copy_from_slice(&buf[e - 16..e]);
    let w = u128::from_le_bytes(w16);
    let valid = !0u128 << (8 * (16 - take));
    let lf = eq_mask16(w, b'\n') & valid;
    let sp = eq_mask16(w, b' ') & valid;
    let k1 = ((135 - lf.leading_zeros()) >> 3) as usize;
    (k1, count_marks16((sp >> (4 * k1)) >> (4 * k1)))
}

/// 8 byte の語 `w` の中で `b` に等しい byte の位置に 0x80 を立てる（誤検出なし。byte 間の繰り上がりもない）。
#[inline(always)]
fn eq_mask(w: u64, b: u8) -> u64 {
    let x = w ^ ONES.wrapping_mul(b as u64);
    !(((x & LOW7) + LOW7) | x | LOW7)
}

/// 立っている 0x80 の数。
#[inline(always)]
fn count_marks(m: u64) -> usize {
    (((m >> 7).wrapping_mul(ONES)) >> 56) as usize
}

/// `bytes` を後ろから読み、最後の LF より後ろにある空白（0x20）の数と、LF があったかを返す。
/// LF がなければ全体の空白の数。8 byte ずつ語で調べる（出力の大半は一致の写しなので、byte ごとの分岐を避ける）。
#[inline(always)]
fn scan_back(bytes: &[u8]) -> (usize, bool) {
    let mut n = 0usize;
    let mut i = bytes.len();
    while i >= 8 {
        let mut w8 = [0u8; 8];
        w8.copy_from_slice(&bytes[i - 8..i]);
        let w = u64::from_le_bytes(w8);
        let lf = eq_mask(w, b'\n');
        let sp = eq_mask(w, b' ');
        if lf == 0 {
            n += count_marks(sp);
            i -= 8;
            continue;
        }
        // 語の中の最後の LF（最も上位の印）の後ろだけを数える。
        let k = 7 - (lf.leading_zeros() as usize >> 3);
        let after = if k == 7 { 0 } else { !0u64 << (8 * (k + 1)) };
        return (n + count_marks(sp & after), true);
    }
    while i > 0 {
        i -= 1;
        let b = bytes[i];
        if b == b'\n' {
            return (n, true);
        }
        n += usize::from(b == b' ');
    }
    (n, false)
}

/// 文脈つきの制御記号の確率（`lc` ごと）。
pub struct LineModel {
    /// (lc, state) ごとの 32 byte の 1 組：[is_match×4（位置 mod 4）, rep0_long×4, is_rep, g0, g1, g2, near_flag, 空き×3]。
    /// 1 つの symbol が読む制御記号の確率が 1 本の cache line に収まる（文脈を広げても読む line が増えない）。
    ctl: Vec<Ctl>,
    pub(super) len: Vec<LenModel>,
    pub(super) rep_len: Vec<LenModel>,
    pos_slot: Vec<[u16; 64]>,
}

/// 32 byte に整列した 1 組（cache line をまたがない）。
#[derive(Clone, Copy)]
#[repr(align(32))]
struct Ctl([u16; 16]);

const CTL_MATCH: usize = 0;
const CTL_REP0_LONG: usize = POS_STATES;
const CTL_IS_REP: usize = 2 * POS_STATES;

impl LineModel {
    /// `on` が false なら何も確保しない（method 4 以外の復号で使わない model）。
    pub fn new(on: bool) -> Self {
        let n = if on { LINE_CTX } else { 0 };
        Self {
            ctl: vec![Ctl([PROB_INIT; 16]); n * STATES],
            len: vec![LenModel::new(); n],
            rep_len: vec![LenModel::new(); n],
            pos_slot: vec![[PROB_INIT; 64]; if on { 8 * LINE_CTX } else { 0 }],
        }
    }

    #[inline(always)]
    pub fn is_match(&mut self, lc: usize, st: usize, ps: usize) -> &mut u16 {
        &mut self.ctl[lc * STATES + st].0[CTL_MATCH + ps]
    }
    #[inline(always)]
    pub fn rep0_long(&mut self, lc: usize, st: usize, ps: usize) -> &mut u16 {
        &mut self.ctl[lc * STATES + st].0[CTL_REP0_LONG + ps]
    }
    #[inline(always)]
    pub fn is_rep(&mut self, lc: usize, st: usize) -> &mut u16 {
        &mut self.ctl[lc * STATES + st].0[CTL_IS_REP]
    }
    #[inline(always)]
    pub fn g0(&mut self, lc: usize, st: usize) -> &mut u16 {
        &mut self.ctl[lc * STATES + st].0[CTL_IS_REP + 1]
    }
    #[inline(always)]
    pub fn g1(&mut self, lc: usize, st: usize) -> &mut u16 {
        &mut self.ctl[lc * STATES + st].0[CTL_IS_REP + 2]
    }
    #[inline(always)]
    pub fn g2(&mut self, lc: usize, st: usize) -> &mut u16 {
        &mut self.ctl[lc * STATES + st].0[CTL_IS_REP + 3]
    }
    #[inline(always)]
    pub fn near_flag(&mut self, lc: usize, st: usize) -> &mut u16 {
        &mut self.ctl[lc * STATES + st].0[CTL_IS_REP + 4]
    }
    #[inline(always)]
    pub fn slot(&mut self, row: usize, lc: usize) -> &mut [u16; 64] {
        &mut self.pos_slot[lc * 8 + row]
    }
}

/// method 4 の符号器。`Encoder` の parse が決めた記号列を、最適 parse の価格とは独立に、文脈つきの確率で書く
/// （parse の価格は method 3 までと同じ model のままなので、method 1〜3 の body は変わらない）。
pub struct LineEnc {
    cap: usize,
    rc: RangeEnc,
    /// literal（16bit）・pos_special・align・近傍の sel/sign/gap（文脈なしの部分）。
    m: Model,
    lm: LineModel,
    ctx: LineCtx,
}

impl LineEnc {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            rc: RangeEnc::new(cap),
            m: Model::new(false, true),
            lm: LineModel::new(true),
            ctx: LineCtx::START,
        }
    }

    /// いまの文脈。
    #[inline(always)]
    fn lc(&self) -> usize {
        self.ctx.lc()
    }

    /// 文脈を 1 symbol 進める。
    #[inline(always)]
    fn step(&mut self, copied: &[u8]) {
        self.ctx.advance(copied);
    }

    /// segment の先頭の状態へ戻す。
    pub fn reset(&mut self) {
        self.rc = RangeEnc::new(self.cap);
        self.m = Model::new(false, true);
        self.lm = LineModel::new(true);
        self.ctx = LineCtx::START;
    }

    pub fn restart_line(&mut self) {
        self.ctx = LineCtx::START;
    }

    pub fn written(&self) -> usize {
        self.rc.written()
    }

    /// segment を閉じて body を返す。
    pub fn finish(&mut self) -> Vec<u8> {
        std::mem::replace(&mut self.rc, RangeEnc::new(0)).finish()
    }

    /// literal 1 byte。`prev1` は literal の文脈（segment 先頭では 0）、`mb` は一致 byte 文脈。
    pub fn literal(&mut self, st: usize, ps: usize, prev1: u8, mb: Option<u8>, byte: u8) {
        let lc = self.lc();
        self.rc.bit(self.lm.is_match(lc, st, ps), 0);
        let base = lit_base(prev1);
        let table = &mut self.m.literal[base..base + 0x300];
        let mut matching = mb.is_some();
        let match_byte = usize::from(mb.unwrap_or(0));
        let mut ctx = 1usize;
        for i in (0..8).rev() {
            let bit = u32::from((byte >> i) & 1);
            let mbit = (match_byte >> i) & 1;
            let node = if matching {
                ((1 + mbit) << 8) + ctx
            } else {
                ctx
            };
            self.rc.bit16(&mut table[node], bit);
            matching = matching && mbit as u32 == bit;
            ctx = (ctx << 1) | bit as usize;
        }
        self.step(&[byte]);
    }

    /// 長さ 1 の rep0（short rep）。`byte` は写した 1 byte。
    pub fn short_rep(&mut self, st: usize, ps: usize, byte: u8) {
        let lc = self.lc();
        self.rc.bit(self.lm.is_match(lc, st, ps), 1);
        self.rc.bit(self.lm.is_rep(lc, st), 1);
        self.rc.bit(self.lm.g0(lc, st), 0);
        self.rc.bit(self.lm.rep0_long(lc, st, ps), 0);
        self.step(&[byte]);
    }

    /// rep 一致（番号 `back` は 0..4、長さ 2 以上）。`copied` は写した byte 列。
    pub fn rep(&mut self, st: usize, ps: usize, back: u32, copied: &[u8]) {
        let lc = self.lc();
        self.rc.bit(self.lm.is_match(lc, st, ps), 1);
        self.rc.bit(self.lm.is_rep(lc, st), 1);
        if back == 0 {
            self.rc.bit(self.lm.g0(lc, st), 0);
            self.rc.bit(self.lm.rep0_long(lc, st, ps), 1);
        } else {
            self.rc.bit(self.lm.g0(lc, st), 1);
            if back == 1 {
                self.rc.bit(self.lm.g1(lc, st), 0);
            } else {
                self.rc.bit(self.lm.g1(lc, st), 1);
                self.rc.bit(self.lm.g2(lc, st), (back == 3) as u32);
            }
        }
        self.lm.rep_len[lc].encode(&mut self.rc, copied.len() as u32 - 2, ps);
        self.step(copied);
    }

    /// 通常の一致（距離 `dist` は 0 始まり）。`nc` は近傍で書く場合の符号（parse 側の `near_code` の結果と同じ）。
    pub(super) fn matched(
        &mut self,
        st: usize,
        ps: usize,
        dist: u32,
        nc: Option<NearCode>,
        copied: &[u8],
    ) {
        let lc = self.lc();
        let len = copied.len();
        self.rc.bit(self.lm.is_match(lc, st, ps), 1);
        self.rc.bit(self.lm.is_rep(lc, st), 0);
        self.rc.bit(self.lm.near_flag(lc, st), nc.is_some() as u32);
        self.lm.len[lc].encode(&mut self.rc, len as u32 - 2, ps);
        if let Some(c) = nc {
            let ls = (len - 2).min(3);
            self.rc.tree(&mut self.m.near_sel[ls], 2, c.i as u32);
            self.rc.bit(&mut self.m.near_sign[c.i], c.neg as u32);
            let gs = pos_slot(c.g);
            self.rc.tree(&mut self.m.near_gap[c.i], 5, gs);
            if gs >= 4 {
                let footer = (gs >> 1) - 1;
                self.rc.direct(c.g - ((2 | (gs & 1)) << footer), footer);
            }
        } else {
            let slot = pos_slot(dist);
            self.rc.tree(self.lm.slot(wide_row(len - 2), lc), 6, slot);
            if slot >= 4 {
                let footer = (slot >> 1) - 1;
                let base = (2 | (slot & 1)) << footer;
                let reduced = dist - base;
                if (slot as usize) < END_POS_MODEL {
                    self.rc.reverse(
                        &mut self.m.pos_special[(base - slot) as usize..],
                        footer,
                        reduced,
                    );
                } else {
                    self.rc.direct(reduced >> 4, footer - 4);
                    self.rc.reverse(&mut self.m.align, 4, reduced & 15);
                }
            }
        }
        self.step(copied);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// byte ごとに後ろから数える素朴な実装（語での走査と同じ結果になることを確かめる基準）。
    fn scan_naive(bytes: &[u8]) -> (usize, bool) {
        let mut n = 0;
        for &b in bytes.iter().rev() {
            if b == b'\n' {
                return (n, true);
            }
            n += usize::from(b == b' ');
        }
        (n, false)
    }

    #[test]
    fn llz_line_advance_tail_matches_advance_for_any_split() {
        let alphabet = [b' ', b' ', b'\n', b'\t', b'a', b'7', 0x8a, 0x0b, 0x21, 0x00];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..3000 {
            let mut buf: Vec<u8> = Vec::new();
            let mut a = LineCtx::START;
            let mut b = LineCtx::START;
            let mut done = 0usize;
            for _ in 0..(1 + next() % 12) {
                let len = 1 + (next() % 60) as usize;
                let lf_rare = round % 4 == 0;
                for _ in 0..len {
                    let r = next();
                    buf.push(if lf_rare && r % 7 != 0 {
                        b' '
                    } else {
                        alphabet[(r >> 8) as usize % alphabet.len()]
                    });
                }
                a.advance(&buf[done..]);
                b.advance_tail(&buf, buf.len() - done);
                done = buf.len();
                assert_eq!(a, b, "{buf:?}");
            }
        }
    }

    #[test]
    fn llz_line_chunk16_matches_the_wide_version() {
        let alphabet = [
            b' ', b'\n', b' ', b'a', 0x8a, 0x0b, 0x21, 0x00, 0xff, 0x0a, 0x20,
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..20000 {
            let buf: Vec<u8> = (0..16 + (next() % 8) as usize)
                .map(|_| alphabet[(next() >> 8) as usize % alphabet.len()])
                .collect();
            let e = buf.len();
            for take in 0..=16 {
                assert_eq!(
                    chunk16(&buf, e, take),
                    chunk16_wide(&buf, e, take),
                    "{buf:?} {take}"
                );
            }
        }
    }

    #[test]
    fn llz_line_scan_back_matches_the_byte_loop() {
        // 空白・LF・タブ・その他と、0x80 以上や 0x0a・0x20 に近い byte（語の誤検出を見る）を混ぜた疑似乱数。
        let alphabet = [
            b' ', b' ', b' ', b'\n', b'\t', b'a', 0x0b, 0x21, 0x1f, 0x8a, 0xa0, 0x00, 0xff, 0x09,
        ];
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..4000 {
            let len = (next() % 70) as usize;
            let dense = round % 3 == 0;
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    let r = next();
                    if dense && r % 9 != 0 {
                        b' '
                    } else {
                        alphabet[(r >> 8) as usize % alphabet.len()]
                    }
                })
                .collect();
            assert_eq!(scan_back(&bytes), scan_naive(&bytes), "{bytes:?}");
        }
    }
}
