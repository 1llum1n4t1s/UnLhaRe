//! 長距離LZ（LLZ1BLK）の range 符号器・復号器と、確率から符号長を見積もる価格表。
//! 符号の規則は LZMA と同じ（11bit 確率、移動量5、上位8bit正規化）。
//! 価格は「bit数×16」の整数で、最適parseの比較だけに使う。

use super::mix::LitMix;

pub const TOP: u32 = 1 << 24;
pub const PROB_INIT: u16 = 1024;
const MOVE_BITS: u32 = 5;
const MODEL_TOTAL: u32 = 1 << 11;

/// 価格の単位：1bit = 16。
pub const BIT_PRICE: u32 = 16;

/// 確率 p（0..2048、上位7bitで引く）から -log2 を引く表。
pub struct Prices {
    table: [u32; 128],
}

impl Prices {
    pub fn new() -> Self {
        let mut table = [0u32; 128];
        for (i, slot) in table.iter_mut().enumerate() {
            let p = (i as f64 * 16.0 + 8.0) / MODEL_TOTAL as f64;
            *slot = (-p.log2() * BIT_PRICE as f64).round() as u32;
        }
        Self { table }
    }

    /// 確率 p の bit を符号化する価格。
    #[inline(always)]
    pub fn bit(&self, p: u16, bit: u32) -> u32 {
        let q = if bit == 0 {
            p as u32
        } else {
            MODEL_TOTAL - p as u32
        };
        self.table[(q >> 4) as usize]
    }

    /// 上位から bits 本の木符号の価格。
    #[inline(always)]
    pub fn tree(&self, probs: &[u16], bits: u32, symbol: u32) -> u32 {
        let mut price = 0;
        let mut m = 1usize;
        for i in (0..bits).rev() {
            let b = (symbol >> i) & 1;
            price += self.bit(probs[m], b);
            m = (m << 1) | b as usize;
        }
        price
    }

    /// 下位から bits 本の逆順木符号の価格。
    #[inline(always)]
    pub fn reverse(&self, probs: &[u16], bits: u32, symbol: u32) -> u32 {
        let mut price = 0;
        let mut m = 1usize;
        for i in 0..bits {
            let b = (symbol >> i) & 1;
            price += self.bit(probs[m], b);
            m = (m << 1) | b as usize;
        }
        price
    }
}

/// 確率 p（11bit、bit=0 の確率）を bit で更新する（LZMA と同じ移動量 5）。符号器・復号器・混合 literal が共有する。
#[inline(always)]
pub fn adapt(p: &mut u16, bit: u32) {
    if bit == 0 {
        *p += ((MODEL_TOTAL - *p as u32) >> MOVE_BITS) as u16;
    } else {
        *p -= *p >> MOVE_BITS;
    }
}

/// 16bit literal 確率（revision 16 の method 3）の初期値（bit=0 の確率 0.5）。
pub const PROB16_INIT: u16 = 32768;
const MOVE_BITS16: u32 = 6;

/// 16bit 確率 p（bit=0 の確率）を bit で更新する（移動量 6）。p は常に [63, 65472] に収まる
/// （符号化には `p >> 4`（[3, 4092]）を渡すので clamp は要らない）。
#[inline(always)]
pub fn adapt16(p: &mut u16, bit: u32) {
    if bit == 0 {
        *p += (65535 - *p) >> MOVE_BITS16;
    } else {
        *p -= *p >> MOVE_BITS16;
    }
}

/// range 符号器。low は桁上がりを持てる 33bit 以上で扱い、cache で遅延出力する。
pub struct RangeEnc {
    low: u64,
    range: u32,
    cache: u8,
    cache_size: u64,
    pub out: Vec<u8>,
}

impl RangeEnc {
    pub fn new(capacity: usize) -> Self {
        Self {
            low: 0,
            range: u32::MAX,
            cache: 0,
            cache_size: 1,
            out: Vec::with_capacity(capacity),
        }
    }

    #[inline(always)]
    fn shift_low(&mut self) {
        if (self.low as u32) < 0xFF00_0000 || (self.low >> 32) != 0 {
            let carry = (self.low >> 32) as u8;
            let mut temp = self.cache;
            loop {
                self.out.push(temp.wrapping_add(carry));
                temp = 0xFF;
                self.cache_size -= 1;
                if self.cache_size == 0 {
                    break;
                }
            }
            self.cache = (self.low >> 24) as u8;
        }
        self.cache_size += 1;
        self.low = ((self.low as u32) << 8) as u64;
    }

    /// 確率 p（11bit、bit=0 の確率）で 1bit を送る。確率は更新しない（2 本の符号器へ同じ確率で書くときに使う）。
    #[inline(always)]
    pub fn bit_fixed(&mut self, p: u16, bit: u32) {
        let bound = (self.range >> 11) * (p as u32);
        if bit == 0 {
            self.range = bound;
        } else {
            self.low += bound as u64;
            self.range -= bound;
        }
        while self.range < TOP {
            self.range <<= 8;
            self.shift_low();
        }
    }

    #[inline(always)]
    pub fn bit(&mut self, p: &mut u16, bit: u32) {
        self.bit_fixed(*p, bit);
        adapt(p, bit);
    }

    /// 外で決めた 12bit 確率（bit=0 の確率、1..=4095）で 1bit を送る（literal の混合。確率の更新は呼び出し側）。
    #[inline(always)]
    pub fn bit12(&mut self, p0: u32, bit: u32) {
        let bound = (self.range >> 12) * p0;
        if bit == 0 {
            self.range = bound;
        } else {
            self.low += bound as u64;
            self.range -= bound;
        }
        while self.range < TOP {
            self.range <<= 8;
            self.shift_low();
        }
    }

    /// 16bit 確率で 1bit を送って確率を更新する（`p >> 4` を `bit12` へ渡す）。
    #[inline(always)]
    pub fn bit16(&mut self, p: &mut u16, bit: u32) {
        self.bit12(u32::from(*p) >> 4, bit);
        adapt16(p, bit);
    }

    pub fn direct(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            self.range >>= 1;
            if (value >> i) & 1 != 0 {
                self.low += self.range as u64;
            }
            while self.range < TOP {
                self.range <<= 8;
                self.shift_low();
            }
        }
    }

    pub fn written(&self) -> usize {
        self.out.len() + self.cache_size as usize
    }

    pub fn finish(mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift_low();
        }
        self.out
    }
}

/// range 復号器。入力末尾を越えた読み出しは 0 を補い、長さの整合は呼び出し側で検査する。
pub struct RangeDec<'a> {
    input: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> RangeDec<'a> {
    pub fn new(input: &'a [u8]) -> Result<Self, String> {
        if input.len() < 5 || input[0] != 0 {
            return Err("range coder header".into());
        }
        let code = u32::from_be_bytes([input[1], input[2], input[3], input[4]]);
        Ok(Self {
            input,
            pos: 5,
            range: u32::MAX,
            code,
        })
    }

    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < TOP {
            self.range <<= 8;
            let b = self.input.get(self.pos).copied().unwrap_or(0);
            self.pos += 1;
            self.code = (self.code << 8) | b as u32;
        }
    }

    #[inline(always)]
    pub fn bit(&mut self, p: &mut u16) -> u32 {
        let bound = (self.range >> 11) * (*p as u32);
        let bit = if self.code < bound {
            self.range = bound;
            *p += ((MODEL_TOTAL - *p as u32) >> MOVE_BITS) as u16;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> MOVE_BITS;
            1
        };
        self.normalize();
        bit
    }

    /// 12bit 確率（bit=0 の確率、1..=4095）で 1bit を読む（符号化側の `bit12` と対）。
    /// 確率が 1/4096 まで小さくなりうるので、range は最大 2 byte 分縮む。符号化側の while と同じ結果になるよう
    /// 正規化を 2 回行う（1 回目で足りれば 2 回目は何もしない）。
    #[inline(always)]
    pub fn bit12(&mut self, p0: u32) -> u32 {
        let bound = (self.range >> 12) * p0;
        let bit = if self.code < bound {
            self.range = bound;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            1
        };
        self.normalize();
        self.normalize();
        bit
    }

    /// 16bit 確率（bit=0 の確率、63..=65472）で 1bit を読んで確率を更新する（`RangeEnc::bit16` と対。method 3 の literal）。
    /// `p >> 4` は 3..=4092 で `bit12` の範囲に収まる。
    #[inline(always)]
    pub fn bit16(&mut self, p: &mut u16) -> u32 {
        let bit = self.bit12(u32::from(*p) >> 4);
        adapt16(p, bit);
        bit
    }

    #[inline(always)]
    pub fn direct(&mut self, count: u32) -> u32 {
        let mut res = 0u32;
        for _ in 0..count {
            self.range >>= 1;
            let t = if self.code >= self.range {
                self.code -= self.range;
                1
            } else {
                0
            };
            res = (res << 1) | t;
            self.normalize();
        }
        res
    }

    #[inline(always)]
    pub fn tree(&mut self, probs: &mut [u16], bits: u32) -> u32 {
        let mut m = 1usize;
        for _ in 0..bits {
            m = (m << 1) | self.bit(&mut probs[m]) as usize;
        }
        (m - (1 << bits)) as u32
    }

    #[inline(always)]
    pub fn reverse(&mut self, probs: &mut [u16], bits: u32) -> u32 {
        let mut m = 1usize;
        let mut sym = 0u32;
        for i in 0..bits {
            let b = self.bit(&mut probs[m]);
            m = (m << 1) | b as usize;
            sym |= b << i;
        }
        sym
    }

    /// 消費した入力 byte 数（末尾の検査用）。
    pub fn consumed(&self) -> usize {
        self.pos
    }
}

/// encoder が使う符号器の抽象。revision 12〜14 は単一の `RangeEnc`、revision 15 は 2 本の符号器を同時に書く
/// `DualEnc`（literal の混合なし・ありの 2 つの body を 1 回の parse で作る）。単相化されるので、
/// 単一の符号器の経路は従来と同じ code・同じ byte になる。
pub trait Coder {
    /// literal の混合（`LitMix`）を使うか（`DualEnc`・`TriEnc`）。
    const MIX: bool;
    /// capacity は出力の見込み（byte）。
    fn new(capacity: usize) -> Self;
    fn bit(&mut self, p: &mut u16, bit: u32);
    fn direct(&mut self, value: u32, count: u32);
    /// literal 1 byte を送る。`probs` は LZMA の literal 確率（直前 byte の文脈 1 つ分）、`mb` は一致byte文脈に
    /// 使う byte。`DualEnc` は混合なし側へ LZMA の確率で、混合あり側へ `lx` で書く（確率の更新は 1 回）。
    fn literal(
        &mut self,
        probs: &mut [u16; 0x300],
        lx: Option<&mut LitMix>,
        prev1: u8,
        mb: Option<u8>,
        byte: u8,
    );
    /// 符号器が書いた body。
    fn finish(self) -> Bodies;
    fn written(&self) -> [usize; 3];

    #[inline(always)]
    fn tree(&mut self, probs: &mut [u16], bits: u32, symbol: u32) {
        let mut m = 1usize;
        for i in (0..bits).rev() {
            let b = (symbol >> i) & 1;
            self.bit(&mut probs[m], b);
            m = (m << 1) | b as usize;
        }
    }

    #[inline(always)]
    fn reverse(&mut self, probs: &mut [u16], bits: u32, symbol: u32) {
        let mut m = 1usize;
        for i in 0..bits {
            let b = (symbol >> i) & 1;
            self.bit(&mut probs[m], b);
            m = (m << 1) | b as usize;
        }
    }
}

/// 符号器が返す body。`plain` は literal の混合なし、`mix` は混合あり（`DualEnc`・`TriEnc`）、
/// `fine` は 16bit literal 確率の body（revision 16 の method 3。`TriEnc`）。
pub struct Bodies {
    pub plain: Vec<u8>,
    pub mix: Option<Vec<u8>>,
    pub fine: Option<Vec<u8>>,
}

impl Coder for RangeEnc {
    const MIX: bool = false;

    fn new(capacity: usize) -> Self {
        RangeEnc::new(capacity)
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16, bit: u32) {
        RangeEnc::bit(self, p, bit);
    }

    #[inline(always)]
    fn direct(&mut self, value: u32, count: u32) {
        RangeEnc::direct(self, value, count);
    }

    /// LZMA の literal 符号（一致byte文脈があれば、一致 bit が違うまで一致 byte の bit で分けた節を使う）。
    #[inline(always)]
    fn literal(
        &mut self,
        probs: &mut [u16; 0x300],
        _lx: Option<&mut LitMix>,
        _prev1: u8,
        mb: Option<u8>,
        byte: u8,
    ) {
        let byte = u32::from(byte);
        let mut matching = mb.is_some();
        let match_byte = u32::from(mb.unwrap_or(0));
        let mut ctx = 1usize;
        for i in (0..8).rev() {
            let bit = (byte >> i) & 1;
            if matching {
                let mbit = ((match_byte >> i) & 1) as usize;
                self.bit(&mut probs[((1 + mbit) << 8) + ctx], bit);
                matching = mbit as u32 == bit;
            } else {
                self.bit(&mut probs[ctx], bit);
            }
            ctx = (ctx << 1) | bit as usize;
        }
    }

    fn finish(self) -> Bodies {
        Bodies {
            plain: RangeEnc::finish(self),
            mix: None,
            fine: None,
        }
    }

    fn written(&self) -> [usize; 3] {
        [RangeEnc::written(self); 3]
    }
}

/// 混合なし側の literal 符号：LZMA の確率で 8bit を書く。節は bit ごとに違うので、更新前の確率をまとめて読んでよい
/// （更新は `LitMix::encode` が、同じ式で 1 回だけ行う）。
#[inline(always)]
fn plain_literal(rc: &mut RangeEnc, probs: &[u16; 0x300], mb: Option<u8>, byte: u8) {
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
        rc.bit_fixed(probs[node], bit);
        matching = matching && mbit as u32 == bit;
        ctx = (ctx << 1) | bit as usize;
    }
}

/// 混合なし（`plain`）と混合あり（`mix`）の 2 本の符号器へ同じ記号列を書く（revision 15 の encoder）。
/// literal 以外の記号は同じ 11bit 確率で両方へ書き、確率の更新は 1 回だけ行う。literal は混合なし側へ
/// LZMA の確率で 8bit を書いてから、混合あり側へ `LitMix::encode`（LZMA の確率の更新を含む）で書く。
/// どちらの側の model・価格・記号列も同一なので、parse は 1 回で済む。
pub struct DualEnc {
    plain: RangeEnc,
    mix: RangeEnc,
}

impl Coder for DualEnc {
    const MIX: bool = true;

    fn new(capacity: usize) -> Self {
        Self {
            plain: RangeEnc::new(capacity),
            mix: RangeEnc::new(capacity),
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16, bit: u32) {
        self.plain.bit_fixed(*p, bit);
        self.mix.bit_fixed(*p, bit);
        adapt(p, bit);
    }

    #[inline(always)]
    fn direct(&mut self, value: u32, count: u32) {
        self.plain.direct(value, count);
        self.mix.direct(value, count);
    }

    fn literal(
        &mut self,
        probs: &mut [u16; 0x300],
        lx: Option<&mut LitMix>,
        prev1: u8,
        mb: Option<u8>,
        byte: u8,
    ) {
        // 混合なし側（更新は混合あり側の `LitMix::encode` が 1 回だけ行う）。
        plain_literal(&mut self.plain, probs, mb, byte);
        // 混合あり側。`DualEnc` を使う encoder は必ず `LitMix` を持つ（`Model::new` が確保する）。
        debug_assert!(lx.is_some(), "DualEnc needs the literal mixer");
        if let Some(lx) = lx {
            lx.encode(probs, &mut self.mix, prev1, mb, byte);
        }
    }

    fn finish(self) -> Bodies {
        Bodies {
            plain: self.plain.finish(),
            mix: Some(self.mix.finish()),
            fine: None,
        }
    }

    fn written(&self) -> [usize; 3] {
        let plain = self.plain.written();
        [plain, self.mix.written(), plain]
    }
}

/// 16bit literal 確率表の長さ（直前 byte の上位 3bit ごとに 0x300 節。`codec::lit_base` と同じ並び）。
const LIT16_LEN: usize = 0x300 << 3;

/// `DualEnc` に、混合なしで 16bit 精度の literal 確率（移動量 6）を使う 3 本目の body（`fine`）を足した revision 16 の符号器。
/// 記号列・literal 以外の model は全 body で共有し、11bit の確率の更新は 1 回だけ（plain・mix の body は
/// `DualEnc` と byte 一致）。16bit の表は `fine` だけが触り、LitMix の状態は `mix` だけが触る。
/// 表は符号器ごと（segment ごと）に初期化される。
pub struct TriEnc {
    plain: RangeEnc,
    mix: RangeEnc,
    fine: RangeEnc,
    lit16: Box<[u16; LIT16_LEN]>,
}

impl Coder for TriEnc {
    const MIX: bool = true;

    fn new(capacity: usize) -> Self {
        let lit16: Box<[u16; LIT16_LEN]> = vec![PROB16_INIT; LIT16_LEN]
            .into_boxed_slice()
            .try_into()
            .expect("literal table length");
        Self {
            plain: RangeEnc::new(capacity),
            mix: RangeEnc::new(capacity),
            fine: RangeEnc::new(capacity),
            lit16,
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16, bit: u32) {
        self.plain.bit_fixed(*p, bit);
        self.mix.bit_fixed(*p, bit);
        self.fine.bit_fixed(*p, bit);
        adapt(p, bit);
    }

    #[inline(always)]
    fn direct(&mut self, value: u32, count: u32) {
        self.plain.direct(value, count);
        self.mix.direct(value, count);
        self.fine.direct(value, count);
    }

    fn literal(
        &mut self,
        probs: &mut [u16; 0x300],
        lx: Option<&mut LitMix>,
        prev1: u8,
        mb: Option<u8>,
        byte: u8,
    ) {
        // (1) 混合なし側：更新前の 11bit 確率で書く。
        plain_literal(&mut self.plain, probs, mb, byte);
        // (2) 16bit 側：自分の表（直前 byte の区画、同じ節の選び方）で書いて更新する。
        let base = 0x300 * (usize::from(prev1) >> 5);
        let table = &mut self.lit16[base..base + 0x300];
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
            self.fine.bit16(&mut table[node], bit);
            matching = matching && mbit as u32 == bit;
            ctx = (ctx << 1) | bit as usize;
        }
        // (3) 混合あり側（11bit の確率を 1 回だけ更新する）。
        debug_assert!(lx.is_some(), "TriEnc needs the literal mixer");
        if let Some(lx) = lx {
            lx.encode(probs, &mut self.mix, prev1, mb, byte);
        }
    }

    fn finish(self) -> Bodies {
        Bodies {
            plain: self.plain.finish(),
            mix: Some(self.mix.finish()),
            fine: Some(self.fine.finish()),
        }
    }

    fn written(&self) -> [usize; 3] {
        [
            self.plain.written(),
            self.mix.written(),
            self.fine.written(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 決定的な疑似乱数（xorshift64）。
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            (self.next() >> 11) % n
        }
    }

    #[test]
    fn adapt16_stays_in_range() {
        for p in 63..=65472u16 {
            for bit in 0..2 {
                let mut q = p;
                adapt16(&mut q, bit);
                assert!((63..=65472).contains(&q), "p {p} bit {bit} -> {q}");
                assert!((3..=4092).contains(&(q >> 4)));
            }
        }
        // 初期値から任意の bit 列（全 0・全 1・交互・乱数）で範囲に収まり、端へ張り付いても外へ出ない。
        let mut rng = Rng(0x1234_5678_9abc_def1);
        for kind in 0..5 {
            let mut p = PROB16_INIT;
            for i in 0..200_000usize {
                let bit = match kind {
                    0 => 0,
                    1 => 1,
                    2 => (i & 1) as u32,
                    3 => rng.below(2) as u32,
                    _ => u32::from(rng.below(50) == 0),
                };
                adapt16(&mut p, bit);
                assert!((63..=65472).contains(&p), "{p}");
            }
        }
        // 全 0 の列は上端（65472）、全 1 の列は下端（63）で止まる。
        let (mut hi, mut lo) = (PROB16_INIT, PROB16_INIT);
        for _ in 0..10_000 {
            adapt16(&mut hi, 0);
            adapt16(&mut lo, 1);
        }
        assert_eq!((hi, lo), (65472, 63));
    }

    fn round_trip16(bits: &[u32]) {
        let mut enc = RangeEnc::new(64);
        let mut p = PROB16_INIT;
        for &b in bits {
            enc.bit16(&mut p, b);
        }
        let body = enc.finish();
        let mut dec = RangeDec::new(&body).unwrap();
        let mut q = PROB16_INIT;
        for (i, &b) in bits.iter().enumerate() {
            assert_eq!(dec.bit16(&mut q), b, "bit {i}");
        }
        assert_eq!(p, q);
    }

    #[test]
    fn bit16_round_trips() {
        let mut rng = Rng(0xdead_beef_cafe_f00d);
        // 確率が端に張り付く長い同一 bit の列（range が 2 byte 縮む）。
        round_trip16(&vec![0; 100_000]);
        round_trip16(&vec![1; 100_000]);
        // 確信の強い列に、まれに逆の bit が入る。
        for odd in [0u32, 1] {
            let bits: Vec<u32> = (0..200_000)
                .map(|_| if rng.below(500) == 0 { odd ^ 1 } else { odd })
                .collect();
            round_trip16(&bits);
        }
        // 乱数・偏りのある列・短い列。
        let bits: Vec<u32> = (0..100_000).map(|_| rng.below(2) as u32).collect();
        round_trip16(&bits);
        let bits: Vec<u32> = (0..100_000)
            .map(|_| u32::from(rng.below(10) == 0))
            .collect();
        round_trip16(&bits);
        for n in 0..40 {
            round_trip16(&bits[..n]);
        }
    }

    #[test]
    fn bit16_decode_does_not_panic_on_garbage() {
        let mut rng = Rng(42);
        assert!(RangeDec::new(&[0, 1, 2]).is_err());
        for len in [5usize, 6, 9, 64, 1000] {
            for _ in 0..20 {
                let mut buf: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                buf[0] = 0;
                let mut dec = RangeDec::new(&buf).unwrap();
                let mut p = PROB16_INIT;
                for _ in 0..20_000 {
                    dec.bit16(&mut p);
                    assert!((63..=65472).contains(&p));
                }
            }
        }
        // 全 0xFF・全 0x00 の入力。
        for fill in [0x00u8, 0xFF] {
            let mut buf = vec![fill; 100];
            buf[0] = 0;
            let mut dec = RangeDec::new(&buf).unwrap();
            let mut p = PROB16_INIT;
            for _ in 0..5_000 {
                dec.bit16(&mut p);
            }
        }
    }

    /// 試験の入力：is_match 風の bit、direct、literal（直前 byte・一致 byte つき）を混ぜた記号列。
    #[derive(Clone, Copy)]
    enum Item {
        Bit(u32),
        Direct(u32, u32),
        Lit { mb: Option<u8>, byte: u8 },
    }

    fn items(seed: u64, n: usize) -> Vec<Item> {
        let mut rng = Rng(seed);
        let mut prev = 0u8;
        (0..n)
            .map(|_| match rng.below(10) {
                0 => Item::Bit(u32::from(rng.below(7) == 0)),
                1 => {
                    let count = 1 + rng.below(12) as u32;
                    Item::Direct(rng.below(1 << count) as u32, count)
                }
                _ => {
                    // 直前 byte に偏りを持たせて確率を動かし、一致 byte は半分の確率で付ける。
                    let byte = if rng.below(3) == 0 {
                        rng.next() as u8
                    } else {
                        prev.wrapping_add(rng.below(3) as u8)
                    };
                    let mb = (rng.below(2) == 0).then(|| {
                        if rng.below(2) == 0 {
                            byte
                        } else {
                            rng.next() as u8
                        }
                    });
                    prev = byte;
                    Item::Lit { mb, byte }
                }
            })
            .collect()
    }

    fn encode_all<R: Coder>(list: &[Item]) -> Bodies {
        let mut rc = R::new(64);
        let mut lit = vec![PROB_INIT; 0x300 << 3];
        let mut flag = PROB_INIT;
        let mut mixer = R::MIX.then(LitMix::new);
        let mut prev = 0u8;
        for it in list {
            match *it {
                Item::Bit(b) => rc.bit(&mut flag, b),
                Item::Direct(v, c) => rc.direct(v, c),
                Item::Lit { mb, byte } => {
                    let base = 0x300 * (usize::from(prev) >> 5);
                    let probs: &mut [u16; 0x300] =
                        (&mut lit[base..base + 0x300]).try_into().unwrap();
                    rc.literal(probs, mixer.as_mut(), prev, mb, byte);
                    prev = byte;
                }
            }
        }
        rc.finish()
    }

    /// 復号側の literal 1 byte。`read` は節の確率の位置を受け取って 1bit を読む（確率の更新は呼び出し側）。
    fn decode_literal(mb: Option<u8>, mut read: impl FnMut(usize) -> u32) -> u8 {
        let mut matching = mb.is_some();
        let match_byte = usize::from(mb.unwrap_or(0));
        let mut sym = 1usize;
        for i in (0..8).rev() {
            let mbit = (match_byte >> i) & 1;
            let node = if matching {
                ((1 + mbit) << 8) + sym
            } else {
                sym
            };
            let bit = read(node);
            matching = matching && bit as usize == mbit;
            sym = (sym << 1) | bit as usize;
        }
        sym as u8
    }

    /// 3 本の body をそれぞれの規則で復号し直し、元の記号列と一致することを確かめる。
    fn check_tri(list: &[Item]) {
        let b = encode_all::<TriEnc>(list);
        let (plain, mix, fine) = (b.plain, b.mix.unwrap(), b.fine.unwrap());
        // plain・mix の body は DualEnc と byte 一致する。
        let d = encode_all::<DualEnc>(list);
        assert_eq!(plain, d.plain, "plain body differs from DualEnc");
        assert_eq!(mix, d.mix.unwrap(), "mix body differs from DualEnc");

        let mut dp = RangeDec::new(&plain).unwrap();
        let mut dm = RangeDec::new(&mix).unwrap();
        let mut df = RangeDec::new(&fine).unwrap();
        // plain は LZMA の 11bit、mix は LitMix（11bit の表を共有する）、fine は 16bit の表。
        let (mut lp, mut lm) = (vec![PROB_INIT; 0x300 << 3], vec![PROB_INIT; 0x300 << 3]);
        let mut lf = vec![PROB16_INIT; 0x300 << 3];
        let (mut fp, mut fm, mut ff) = (PROB_INIT, PROB_INIT, PROB_INIT);
        let mut mixer = LitMix::new();
        let mut prev = 0u8;
        for (i, it) in list.iter().enumerate() {
            match *it {
                Item::Bit(want) => {
                    assert_eq!(dp.bit(&mut fp), want, "plain bit {i}");
                    assert_eq!(dm.bit(&mut fm), want, "mix bit {i}");
                    assert_eq!(df.bit(&mut ff), want, "fine bit {i}");
                }
                Item::Direct(v, c) => {
                    assert_eq!(dp.direct(c), v, "plain direct {i}");
                    assert_eq!(dm.direct(c), v, "mix direct {i}");
                    assert_eq!(df.direct(c), v, "fine direct {i}");
                }
                Item::Lit { mb, byte } => {
                    let base = 0x300 * (usize::from(prev) >> 5);
                    let got = decode_literal(mb, |n| dp.bit(&mut lp[base + n]));
                    assert_eq!(got, byte, "plain literal {i}");
                    let probs: &mut [u16; 0x300] =
                        (&mut lm[base..base + 0x300]).try_into().unwrap();
                    assert_eq!(
                        mixer.decode(probs, &mut dm, prev, mb),
                        byte,
                        "mix literal {i}"
                    );
                    let got = decode_literal(mb, |n| df.bit16(&mut lf[base + n]));
                    assert_eq!(got, byte, "fine literal {i}");
                    prev = byte;
                }
            }
        }
    }

    #[test]
    fn tri_encoder_bodies_decode_and_match_dual() {
        for (seed, n) in [(1u64, 0usize), (2, 1), (3, 50), (4, 5_000), (5, 60_000)] {
            check_tri(&items(seed, n));
        }
        // 同じ byte の長い列（確率が端へ張り付く）。
        let list: Vec<Item> = (0..30_000)
            .map(|_| Item::Lit {
                mb: Some(b'a'),
                byte: b'a',
            })
            .collect();
        check_tri(&list);
    }
}
