//! 長距離LZ（LLZ1BLK）。大きな file の segment を、同じ file の過去（窓の範囲）を参照できる LZMA 系の記号で符号化する。
//!
//! 形式の定数（`LHC_FORMAT.md` に記す。worker 数などから決めない）:
//! - wave は 2 segment。segment 長・近傍符号の有無は archive revision ごとの `Layout`（`layout_for`）で決まる。
//! - segment k（file 内の番号）は、自分の segment と、wave の開始（k を 2 で切り捨てた segment の先頭）
//!   より前の同じ file のデータだけを参照できる。同じ wave の他 segment は参照しない。
//!   これにより、同じ wave の 2 segment は並列に復号できる。
//! - 参照距離は窓（`Layout::window`）未満。参照は file を越えない（block の復号には同じ file の履歴だけを使う）。
//! - LLZ1BLK は 8MiB 以上の entry にだけ現れてよい。読み手はその entry についてだけ履歴を保持する。
//! - segment ごとに model・状態・rep 履歴・range 符号器を初期化する。符号化で縮まない segment は
//!   無圧縮（method 0）で格納する。
//!
//! frame（32B の header ＋ payload）:
//!   0..8 magic、8..10 frame revision（archive revision と 1 対 1）、10 method（0 無圧縮／1〜4 LZ。許す method は frame revision で決まる）、
//!   12..16 生データ長、16..20 payload 長、20..24 生データの CRC32、
//!   24..28 wire CRC（header の 0..24 と 28..32、payload を通した CRC32）、28..32 予約0。
//!
//! frame revision 2（archive revision 13）は、通常の一致の距離を更新前の rep 距離との差で書く近傍符号を
//! 加える。配置は frame revision 1 と同じで、header の frame revision と body の bit 列だけが違う。
//!
//! frame revision 3（archive revision 14）は、body の bit 列は frame revision 2 と同じで、segment を 4MiB に
//! 広げる（生データ長は 1..=4MiB。最後の端数 segment も可）。wave は 8MiB、参照は自 segment と
//! wave 開始より前 64MiB の同じ file のデータだけ。
//!
//! frame revision 4（archive revision 15）は、frame revision 3 と同じ segment・参照範囲・近傍符号に、
//! 次の符号の変更を加える。
//! - 距離 slot の文脈を、長さ-2 の 8 区分（0、1、2、3、4〜5、6〜9、10〜21、22 以上）にする。
//!   近傍の基準番号の文脈は min(長さ-2, 3) のまま。
//! - method byte で literal の混合の有無を示す：0 無圧縮、1 LZ（混合なし）、2 LZ（literal の各 bit の確率を、
//!   LZMA と同じ確率と直前 1 byte 全体の文脈の確率の整数の logistic 混合で決める。`mix.rs`）。
//!   frame revision 1〜3 は method 2 を、frame revision 4 は method 3 以上を拒否する。
//! - 混合を使うかは wave（2 segment）単位で encoder が選ぶ（`choose_mix`：縮みと literal の密度）。wave 内の 2 frame の method が
//!   そろうことは形式の規則ではなく（`validate_frame` は frame 単独の検査）、encoder が無圧縮の frame を除いて
//!   そろえる。method 1 の復号は混合の model を持たず、frame revision 3 と同じ速さで復号する。
//!
//! frame revision 6（archive revision 17）は、body の bit 列を frame revision 5 と同じにして、参照できる窓だけを
//! 128MiB に広げる（header の frame revision 値と参照できる距離だけが違う）。
//!
//! frame revision 7（archive revision 18）は、frame revision 6 の method 0〜3 に method 4 を加える。method 4 は literal を
//! method 3 と同じ 16bit 確率で符号化し、制御記号（is_match・is_rep・g0〜g2・rep0_long・near_flag・len・rep_len・距離 slot）の確率を、
//! 行の中の位置の文脈 `LineCtx`（segment の先頭からの、直近の LF の後の空白の数 0〜15 と直前 1 byte の種類 5 通りの 80 通り）ごとに
//! 持つ（`codec/line.rs`）。parse は method 1〜3 と同じ価格のままなので、method 1〜3 の body は revision 17 と byte 一致する。
//! frame ごとに、revision 17 の規則で選んだ method の実効長より 0.3% 以上小さいときだけ method 4 にする（`choose_line`）。
//!
//! 作成時は file 全体を memory に置き、窓長＋探索単位（1MiB）の二分木（revision 12〜16 は約 520MiB、revision 17 は
//! 最大約 1032MiB）を使う。これは製品の codec 予算（64MiB）を超えるため、2026-11-14 に本人が大きな file に限って許可した
//! （revision 17 の 2GiB 以内は 2026-11 の承認）。
mod codec;
mod mf;
mod mix;
mod par;
mod rc;

use crc_fast::{CrcAlgorithm, Digest, checksum};

pub const MAGIC: &[u8; 8] = b"LLZ1BLK\0";
pub const HEADER: usize = 32;
/// 同時に復号できる segment の数（wave 幅）。
pub const WAVE: usize = 2;
/// LLZ1BLK を使ってよい entry の最小長。
pub const MIN_ENTRY: u64 = 8 << 20;
/// 符号化器が LLZ1BLK を使う entry の最大長（file 全体を memory に置くための上限）。
/// これを超える entry は従来の block（revision 11 の候補）で格納する。読み手の制約ではない。
pub const MAX_ENCODE_ENTRY: u64 = 512 << 20;
/// 作成時に必要な codec memory の見積もり（木 520MiB（窓 64MiB＋探索単位 1MiB の二分木）、hash 先頭 64MiB、
/// 一致置き場の上限 512MiB、位置索引 32MiB、探索単位の前処理 32MiB（1Mi 位置 × 16B の2組）の合計 1160MiB。
/// file 自体の buffer は別に entry 長だけ要る）。revision 12・13 用。
pub const CREATE_MEMORY_BYTES: u64 = (520 + 64 + 512 + 32 + 32) << 20;
/// revision 14（segment 4MiB、探索単位 1MiB）の見積もり：木 520MiB（窓 64MiB＋単位 1MiB の二分木）、
/// hash 先頭 64MiB、位置索引 128MiB（4 segment × 4Mi × 8B）、一致置き場の目標上限 `POOL_BUDGET`（640MiB）、
/// 探索単位の前処理 32MiB（1Mi 位置 × 16B の2組）、2/3byte hash 表・encoder・処理中の body と frame の
/// 余裕 64MiB の合計（1448MiB）。file 自体の buffer（最大 512MiB）は別に要る。
pub const CREATE_MEMORY_BYTES_WIDE: u64 = (520 + 64 + 128 + 640 + 32 + 64) << 20;
/// revision 15（revision 14 に slot 文脈 8 区分と wave ごとの literal の混合を加える）の見積もり：revision 14 の
/// 1448MiB に、parse する encoder（batch は最大 4）が混合あり・なしの 2 つの body を持つ分（segment の出力の
/// 見込みは 4MiB 以下で、batch 4 と wave の保留 2 segment の 2 本ぶんで約 48MiB）と、混合表（`LitMix` の 128KiB と重み）、
/// 価格表の増分を足して余裕を持たせた 1480MiB。file 自体の buffer（最大 512MiB）は別に要る。
pub const CREATE_MEMORY_BYTES_MIX: u64 = 1480 << 20;
/// revision 16（revision 15 に 16bit literal の 3 本目の body を加える）の見積もり：revision 15 の 1480MiB に、
/// 3 本目の body（batch 4 と frame の保留で約 24MiB）と segment ごとの 16bit 表（12KiB）の分を足して余裕を持たせた
/// 1520MiB（2GiB 以内）。file 自体の buffer（最大 512MiB）は別に要る。
pub const CREATE_MEMORY_BYTES_FINE: u64 = 1520 << 20;
/// revision 17（窓 128MiB）の作成メモリの事前検査の値（1920MiB）。entry 長を知らない段階の下限で、実際の見積もりは
/// `create_estimate_far`（木 8B × (窓＋1MiB)、hash 先頭・索引・前処理・余裕の 360MiB、一致置き場 `pool_budget_for`）で、
/// entry 長 L ごとに「見積もり＋L ≤ 2032MiB」になるよう置き場を絞る。file 自体の buffer（最大 512MiB）は別に要る。
pub const CREATE_MEMORY_BYTES_FAR: u64 = 1920 << 20;
/// revision 18（窓 128MiB、method 4 の 4 本目の body）の作成メモリの事前検査の値。revision 17 と同じ 1920MiB で、
/// 配分（`pool_budget_for`）も同じ。4 本目の body と行の文脈の model は実測で約 6MiB（最悪でも約 24MiB）しか増えず、
/// revision 17 の固定の見積もり 360MiB の余裕 64MiB に収まる。
pub const CREATE_MEMORY_BYTES_LINE: u64 = CREATE_MEMORY_BYTES_FAR;
/// revision 17 で窓 128MiB のまま符号化する entry の最大長。これを超える entry は窓 64MiB で符号化する
/// （木の大きさを抑え、file buffer と合わせて 2032MiB に収めるため。形式の窓は 128MiB のまま）。
pub const FAR_FULL_WINDOW_MAX_ENTRY: u64 = 256 << 20;
/// revision 17 の作成が許す全体（entry の buffer を含む）の上限。
const FAR_TOTAL_BUDGET: u64 = 2032 << 20;
/// 一致置き場の下限（`pool_budget_for`）。
const FAR_POOL_MIN: u64 = 384 << 20;
/// 木・置き場を除く作成メモリの固定の見積もり。
const FAR_FIXED: u64 = 360 << 20;
/// 一致探索の深さと、先読みを打ち切る一致長（7-Zip の mx9・fb273 に当たる）。
const CUT: u32 = 152;
const NICE: usize = 273;

/// frame revision 1（archive revision 12）：従来の距離符号。
pub const FRAME_REV_1: u16 = 1;
/// frame revision 2（archive revision 13）：近傍距離符号を加える。frame の配置は revision 1 と同じで、
/// header の 8..10 の値だけが違う。読み手は archive revision と frame revision を 1 対 1 に対応づけ、
/// 一致しない frame（旧読取器が新 frame を、新読取器が旧 frame を取り違える形）を受け入れない。
pub const FRAME_REV_2: u16 = 2;
/// frame revision 3（archive revision 14）：bit 列は frame revision 2 と同じで、segment を 4MiB にする。
pub const FRAME_REV_3: u16 = 3;
/// frame revision 4（archive revision 15）：frame revision 3 に literal の混合と slot 文脈の長さ 8 区分を加える。
/// frame の配置・segment・参照範囲は frame revision 3 と同じで、header の値と body の bit 列だけが違う。
pub const FRAME_REV_4: u16 = 4;
/// frame revision 5（archive revision 16）：frame revision 4 に、16bit 精度の literal 確率（method 3）を加える。
/// frame の配置・segment・参照範囲・method 1・2 の bit 列は frame revision 4 と同じ。
pub const FRAME_REV_5: u16 = 5;
/// frame revision 6（archive revision 17）：body の bit 列・method は frame revision 5 と同じで、参照できる窓だけを
/// 128MiB に広げる。header の frame revision 値と参照できる距離だけが違う。
pub const FRAME_REV_6: u16 = 6;
/// frame revision 7（archive revision 18）：frame revision 6 の method 0〜3 に、制御記号の確率を行の中の位置の
/// 文脈（`codec::LineCtx`）ごとに持つ method 4 を加える。frame の配置・segment・窓は frame revision 6 と同じで、
/// header の値と method 4 の body の bit 列だけが違う。method 1〜3 の body は frame revision 6 と同じ bit 列。
pub const FRAME_REV_7: u16 = 7;
pub const FRAME_REV_8: u16 = 8;

/// LLZ1BLK frame の method byte（offset 10）。
pub const METHOD_STORED: u8 = 0;
/// LZ（literal は LZMA と同じ符号）。
pub const METHOD_LZ: u8 = 1;
/// LZ（literal の混合あり）。frame revision 4 以降が許す。
pub const METHOD_LZ_MIX: u8 = 2;
/// LZ（literal は混合なしの 16bit 確率、移動量 6）。frame revision 5 以降が許す。
pub const METHOD_LZ_FINE: u8 = 3;
/// LZ（literal は method 3 と同じ。制御記号の確率が行の中の位置の文脈ごと）。
pub const METHOD_LZ_LINE: u8 = 4;

/// archive revision ごとの LLZ1BLK の形式（frame revision・segment 長・近傍符号・混合）。
/// segment 長は 2 の冪で、復号器の位置計算を shift と mask で行う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub frame_rev: u16,
    pub segment: usize,
    pub near: bool,
    /// literal の混合と slot 文脈の長さ 8 区分（frame revision 4 以降。near も true）。
    pub mix: bool,
    /// 16bit literal 確率の method 3（frame revision 5 以降。mix も true）。
    pub fine: bool,
    /// 行の中の位置の文脈つきの method 4（frame revision 7。fine も true）。
    pub line: bool,
    pub raw: bool,
    /// 参照できる最大距離（この値未満、byte）。revision 12〜16 は 64MiB、revision 17 は 128MiB。
    pub window: usize,
}

/// revision 12〜16 の参照窓（64MiB）。
const WINDOW_64: usize = 64 << 20;
/// revision 17 の参照窓（128MiB）。
const WINDOW_128: usize = 128 << 20;

pub const LAYOUT_12: Layout = Layout {
    frame_rev: FRAME_REV_1,
    segment: 1 << 20,
    near: false,
    mix: false,
    fine: false,
    line: false,
    raw: false,
    window: WINDOW_64,
};
pub const LAYOUT_13: Layout = Layout {
    frame_rev: FRAME_REV_2,
    segment: 1 << 20,
    near: true,
    mix: false,
    fine: false,
    line: false,
    raw: false,
    window: WINDOW_64,
};
pub const LAYOUT_14: Layout = Layout {
    frame_rev: FRAME_REV_3,
    segment: 4 << 20,
    near: true,
    mix: false,
    fine: false,
    line: false,
    raw: false,
    window: WINDOW_64,
};
pub const LAYOUT_15: Layout = Layout {
    frame_rev: FRAME_REV_4,
    segment: 4 << 20,
    near: true,
    mix: true,
    fine: false,
    line: false,
    raw: false,
    window: WINDOW_64,
};
pub const LAYOUT_16: Layout = Layout {
    frame_rev: FRAME_REV_5,
    segment: 4 << 20,
    near: true,
    mix: true,
    fine: true,
    line: false,
    raw: false,
    window: WINDOW_64,
};
/// revision 17：revision 16 と同じ符号で、frame revision 6、窓 128MiB。
pub const LAYOUT_17: Layout = Layout {
    frame_rev: FRAME_REV_6,
    segment: 4 << 20,
    near: true,
    mix: true,
    fine: true,
    line: false,
    raw: false,
    window: WINDOW_128,
};
/// revision 18：revision 17 に行の中の位置の文脈つきの method 4 を加える。frame revision 7、窓 128MiB。
pub const LAYOUT_18: Layout = Layout {
    frame_rev: FRAME_REV_7,
    segment: 4 << 20,
    near: true,
    mix: true,
    fine: true,
    line: true,
    raw: false,
    window: WINDOW_128,
};
pub const LAYOUT_19: Layout = Layout {
    frame_rev: FRAME_REV_8,
    raw: true,
    ..LAYOUT_18
};

/// archive revision に対応する形式（LLZ1BLK を持てない revision は None）。
pub fn layout_for(archive_revision: u8) -> Option<Layout> {
    match archive_revision {
        12 => Some(LAYOUT_12),
        13 => Some(LAYOUT_13),
        14 => Some(LAYOUT_14),
        15 => Some(LAYOUT_15),
        16 => Some(LAYOUT_16),
        17 => Some(LAYOUT_17),
        18 => Some(LAYOUT_18),
        19 => Some(LAYOUT_19),
        _ => None,
    }
}

impl Layout {
    fn shift(self) -> u32 {
        self.segment.trailing_zeros()
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    checksum(CrcAlgorithm::Crc32IsoHdlc, bytes) as u32
}

fn field(frame: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(frame[at..at + 4].try_into().unwrap())
}

/// 履歴なしでできる検査（header の正規性・長さ・wire CRC）。一覧や事前走査でも使う。
/// `layout` は書庫の revision が許す形式（`layout_for`）。生データ長は `expected`（1..=segment）と一致する。
pub fn validate_frame(frame: &[u8], expected: usize, layout: Layout) -> Result<(), String> {
    if frame.len() < HEADER || frame.get(..8) != Some(&MAGIC[..]) {
        return Err("LLZ1BLK header".into());
    }
    let max_method = if layout.line {
        METHOD_LZ_LINE
    } else if layout.fine {
        METHOD_LZ_FINE
    } else if layout.mix {
        METHOD_LZ_MIX
    } else {
        METHOD_LZ
    };
    if u16::from_le_bytes([frame[8], frame[9]]) != layout.frame_rev
        || frame[10] > max_method
        || frame[11] > u8::from(layout.raw)
        || frame[28..32] != [0; 4]
    {
        return Err("LLZ1BLK revision/method/reserved".into());
    }
    let raw = field(frame, 12) as usize;
    let payload = field(frame, 16) as usize;
    if raw != expected || raw == 0 || raw > layout.segment || HEADER + payload != frame.len() {
        return Err("LLZ1BLK lengths".into());
    }
    // 無圧縮は payload が生データそのもの。LZ は生データより短い場合だけ（そうでなければ無圧縮にする）。
    if (frame[10] == METHOD_STORED && payload != raw)
        || (frame[10] != METHOD_STORED && (payload < 5 || payload >= raw))
    {
        return Err("LLZ1BLK canonical method".into());
    }
    raw_chunks(frame, raw)?;
    let mut wire = Digest::new(CrcAlgorithm::Crc32IsoHdlc);
    wire.update(&frame[..24]);
    wire.update(&frame[28..]);
    if wire.finalize() as u32 != field(frame, 24) {
        return Err("LLZ1BLK wire CRC".into());
    }
    Ok(())
}

fn raw_chunks(frame: &[u8], raw: usize) -> Result<(codec::RawChunks<'_>, &[u8]), String> {
    let payload = &frame[HEADER..];
    if frame[11] == 0 {
        return Ok((codec::RawChunks::NONE, payload));
    }
    if frame[10] == METHOD_STORED {
        return Err("LLZ1BLK raw chunks in a stored frame".into());
    }
    let (table, rest) = payload
        .split_first_chunk()
        .ok_or("LLZ1BLK raw chunk table")?;
    let table = codec::RawTable(*table);
    let whole = raw / codec::RAW_CHUNK;
    let data_len = table.count() * codec::RAW_CHUNK;
    if table.is_empty()
        || data_len >= raw
        || (whole..codec::RAW_TABLE_BYTES * 8).any(|index| table.contains(index))
    {
        return Err("LLZ1BLK raw chunk table".into());
    }
    let (data, body) = rest
        .split_at_checked(data_len)
        .filter(|(_, body)| body.len() >= 5)
        .ok_or("LLZ1BLK raw chunk lengths")?;
    Ok((codec::RawChunks { table, data }, body))
}

/// segment の wave 開始位置（file 内の byte 位置）。
pub fn wave_start(block: usize, layout: Layout) -> usize {
    block / WAVE * WAVE * layout.segment
}

/// 履歴として必要な範囲の先頭（wave 開始から窓長だけ前、file 先頭より前には出ない）。
pub fn history_start(block: usize, layout: Layout) -> usize {
    wave_start(block, layout).saturating_sub(layout.window)
}

/// file 内の segment 番号 `block` の frame を復号する。`base` は file の byte 位置
/// `base_start..wave_start(block)` の履歴（`base_start <= history_start(block)` なら十分）。
/// 窓・規則の外を指す参照、壊れた payload、CRC の不一致は誤りとして返す。
#[cfg(test)]
pub fn decode_frame(
    frame: &[u8],
    expected: usize,
    block: usize,
    base: &[u8],
    base_start: usize,
    layout: Layout,
) -> Result<Vec<u8>, String> {
    decode_with(
        frame,
        expected,
        block,
        &codec::SliceBase {
            data: base,
            start: base_start,
        },
        layout,
    )
}

/// `decode_frame` と同じだが、履歴を segment の列（segment 番号 `first` から wave 開始まで、各 segment 長）で渡す。
pub fn decode_frame_blocks<T: AsRef<[u8]>>(
    frame: &[u8],
    expected: usize,
    block: usize,
    blocks: &[T],
    first: usize,
    layout: Layout,
) -> Result<Vec<u8>, String> {
    if blocks.iter().any(|b| b.as_ref().len() != layout.segment) {
        return Err("LLZ1BLK history block size".into());
    }
    decode_with(
        frame,
        expected,
        block,
        &codec::BlocksBase {
            blocks,
            first,
            shift: layout.shift(),
        },
        layout,
    )
}

fn decode_with(
    frame: &[u8],
    expected: usize,
    block: usize,
    base: &impl codec::Base,
    layout: Layout,
) -> Result<Vec<u8>, String> {
    validate_frame(frame, expected, layout)?;
    let payload = &frame[HEADER..];
    let raw = if frame[10] == METHOD_STORED {
        payload.to_vec()
    } else {
        let start = block * layout.segment;
        let scope = mf::Scope {
            end: start + expected,
            seg_start: start,
            wave_start: wave_start(block, layout),
        };
        let mut own = Vec::new();
        own.try_reserve_exact(expected)
            .map_err(|_| "LLZ1BLK allocation".to_string())?;
        // 近傍符号（frame revision 1 だけ無し）・slot 文脈 8 区分（frame revision 4 以降）・literal の混合
        // （frame revision 4 以降の method 2）・16bit literal 確率（frame revision 5 以降の method 3）・行の中の位置の
        // 文脈（frame revision 7 の method 4）で単相化した復号器を選ぶ。method 1 の経路は混合の model を持たない。
        // validate_frame が、frame revision と archive revision の対応を確かめ、混合のない revision の method 2 と、
        // revision 16 以降以外の method 3 を拒否済み。
        use codec::{LIT_FINE, LIT_LZMA, LIT_MIX};
        let window = layout.window;
        let (raw, body) = raw_chunks(frame, expected)?;
        if layout.mix {
            match frame[10] {
                METHOD_LZ_LINE => codec::decode_runs::<true, true, LIT_FINE, true>(
                    body, base, &mut own, &scope, window, &raw,
                )?,
                METHOD_LZ_FINE => codec::decode_runs::<true, true, LIT_FINE, false>(
                    body, base, &mut own, &scope, window, &raw,
                )?,
                METHOD_LZ_MIX => codec::decode_runs::<true, true, LIT_MIX, false>(
                    body, base, &mut own, &scope, window, &raw,
                )?,
                _ => codec::decode_runs::<true, true, LIT_LZMA, false>(
                    body, base, &mut own, &scope, window, &raw,
                )?,
            }
        } else if layout.near {
            codec::decode_segment::<true, false, LIT_LZMA, false>(
                payload, base, &mut own, &scope, window,
            )?;
        } else {
            codec::decode_segment::<false, false, LIT_LZMA, false>(
                payload, base, &mut own, &scope, window,
            )?;
        }
        if own.len() != expected {
            return Err("LLZ1BLK decoded size".into());
        }
        own
    };
    if crc32(&raw) != field(frame, 20) {
        return Err("LLZ1BLK raw CRC".into());
    }
    Ok(raw)
}

fn frame(method: u8, raw: &[u8], payload: &[u8], frame_rev: u16) -> Vec<u8> {
    frame_with_flag(method, 0, raw, payload, frame_rev)
}

fn frame_with_flag(method: u8, flag: u8, raw: &[u8], payload: &[u8], frame_rev: u16) -> Vec<u8> {
    let mut f = Vec::with_capacity(HEADER + payload.len());
    f.extend_from_slice(MAGIC);
    f.extend_from_slice(&frame_rev.to_le_bytes());
    f.push(method);
    f.push(flag);
    f.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    f.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    f.extend_from_slice(&crc32(raw).to_le_bytes());
    f.extend_from_slice(&[0; 8]);
    f.extend_from_slice(payload);
    let mut wire = Digest::new(CrcAlgorithm::Crc32IsoHdlc);
    wire.update(&f[..24]);
    wire.update(&f[28..]);
    let value = wire.finalize() as u32;
    f[24..28].copy_from_slice(&value.to_le_bytes());
    f
}

/// 一致置き場の確保量の目標上限（revision 14・15）。1 segment（4MiB）の置き場は通常 100MiB 前後で、
/// 4 segment の batch と探索単位の増分（`MAX_PAIRS` × 1MiB × 5B ＝ 80MiB）が収まる。
pub const POOL_BUDGET: usize = 640 << 20;

/// 符号化が使う窓の長さ（byte）。形式の窓（`layout.window`）以下で、木の大きさを決める。file 長 `len` を超えず
/// （最小 64KiB）、距離は常に形式の窓未満。revision 17 は、`FAR_FULL_WINDOW_MAX_ENTRY` を超える entry を 64MiB にする
/// （作成メモリを 2GiB 以内に収めるため。出力は len とデータだけで決まる）。
fn encode_window(layout: Layout, len: usize) -> usize {
    if is_far(layout) && len as u64 > FAR_FULL_WINDOW_MAX_ENTRY {
        return WINDOW_64;
    }
    layout.window.min(len.max(1 << 16))
}

/// 窓 128MiB の形式か。作成の配分（木・置き場の絞り込み）が同じ規則に従う。
fn is_far(layout: Layout) -> bool {
    layout.window == WINDOW_128
}

/// 窓 128MiB の形式の一致置き場の上限（byte）。`min(640MiB, 2032MiB − 360MiB − len − 8 × (W + 1MiB))`
/// （W は `encode_window`）を、下限 384MiB で止める。revision 18 の 4 本目の body（method 4）と行の文脈の model は
/// 実測で revision 17 より約 6MiB しか増えず（最悪でも約 24MiB）、固定の 360MiB の余裕 64MiB に収まるので、
/// 配分は revision 17 と同じにする（置き場を削ると一致置き場の上限に近づく早めの parse が増え、作成が遅くなる）。
/// 他の revision は `POOL_BUDGET`。
fn pool_budget_for(layout: Layout, len: usize) -> u64 {
    if !is_far(layout) {
        return POOL_BUDGET as u64;
    }
    let tree = 8 * (encode_window(layout, len) as u64 + (1 << 20));
    FAR_TOTAL_BUDGET
        .saturating_sub(FAR_FIXED)
        .saturating_sub(len as u64)
        .saturating_sub(tree)
        .min(POOL_BUDGET as u64)
        .max(FAR_POOL_MIN)
}

/// 窓 128MiB の形式の作成時の見積もり（entry の buffer を除く、byte）：木 8B × (窓＋1MiB)、固定の見積もり
/// （hash 先頭 64MiB・位置索引 128MiB・探索単位の前処理 32MiB・余裕 64MiB・2〜3 本目の body 72MiB の 360MiB）、
/// 一致置き場の上限。
#[cfg(test)]
fn create_estimate_far(layout: Layout, len: usize) -> u64 {
    8 * (encode_window(layout, len) as u64 + (1 << 20)) + FAR_FIXED + pool_budget_for(layout, len)
}

/// 作成の配分（形式ではなく、出力 byte に影響しない資源の割り当て）。
/// 探索単位はどの revision も 1MiB（thread 同期の単位。前処理の大きさと木の余白を決める）。
/// revision 12・13 は 4 segment（4MiB）を一度に parse し、置き場に上限を設けない。
/// revision 14・15 は parse の batch は最大 4 segment（16MiB）で、置き場は `POOL_BUDGET` に収める。
/// revision 17 は entry 長 `len` に応じて置き場の上限を絞り、作成の全体（entry の buffer を含む）を 2032MiB に収める
/// （`pool_budget_for`）。他の revision の配分は `len` によらず変わらない。
fn plan_for(layout: Layout, threads: usize, len: usize) -> par::Plan {
    if is_far(layout) {
        par::Plan {
            find_unit: 1 << 20,
            batch: threads.clamp(1, 4),
            pool_budget: pool_budget_for(layout, len) as usize,
            chunk_matches: (1 << 20) / 8,
        }
    } else if layout == LAYOUT_14 || layout == LAYOUT_15 || layout == LAYOUT_16 {
        par::Plan {
            find_unit: 1 << 20,
            batch: threads.clamp(1, 4),
            pool_budget: POOL_BUDGET,
            chunk_matches: (1 << 20) / 8,
        }
    } else {
        par::Plan {
            find_unit: 1 << 20,
            batch: 4,
            pool_budget: usize::MAX,
            chunk_matches: (1 << 20) / 8,
        }
    }
}

/// file 全体を segment ごとの LLZ1BLK frame にし、segment 番号順に sink へ渡す。threads 本で
/// 並列化するが、frame の byte は thread 数によらず同じ。frame は batch ごとに順に渡すので、
/// 全 frame を溜めない。
pub fn encode_file(
    data: &[u8],
    threads: usize,
    layout: Layout,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    if (data.len() as u64) < MIN_ENTRY || data.len() as u64 > MAX_ENCODE_ENTRY {
        return Err("LLZ1BLK entry size outside the encoder range".into());
    }
    encode_blocks_with(
        data,
        threads,
        layout,
        &plan_for(layout, threads, data.len()),
        sink,
    )
    .map(|_| ())
}

/// wave（2 segment）ごとの literal の混合の選び方。製品は `Auto`、試験と診断（環境変数 `LLZ_MIX_CHOICE`）は
/// 他の 2 つで強制できる（内部 API）。
// 強制の値（AllMix・AllPlain・AllFine）は試験と feature `llz-diag` の診断だけが作る。
#[cfg_attr(not(any(test, feature = "llz-diag")), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixChoice {
    /// wave の縮みが 0.3% 以上で、literal が生データ 8 byte あたり 1 個以下のときだけ混合する（`choose_mix`）。
    Auto,
    /// すべての wave を混合ありで格納する（有効な body がある frame）。
    AllMix,
    /// すべての wave を混合なしで格納する。
    AllPlain,
    /// すべての frame を 16bit literal 確率（method 3）で格納する（revision 16 だけ。他の revision は拒否する）。
    AllFine,
    /// すべての frame を行の文脈（method 4）で格納する。
    AllLine,
}

/// revision 16 の frame ごとの method の選び方（encoder の方針で、形式ではない。どの method も復号できる）。
/// `p1`・`p3`・`m` は混合なし・16bit・混合ありの body の実効長（格納できなければ生データ長）、`literals` は
/// frame の literal の数。規則 B：速い側の小さいほう F = min(P1, P3) を基準に、混合は `choose_mix` の規則（F 比 0.3% 以上
/// 縮み、literal の密度の上限）を満たすときだけ。そうでなければ F の側（16bit が小さければ method 3、同じか大きければ
/// method 1）。16bit が速く小さい frame では、混合の縮みが 16bit に対する 0.3% に届かない限り混合しない。
fn pick_method16(
    choice: MixChoice,
    raw_len: usize,
    p1: usize,
    p3: usize,
    m: usize,
    literals: usize,
) -> u8 {
    match choice {
        MixChoice::AllPlain => METHOD_LZ,
        MixChoice::AllMix => METHOD_LZ_MIX,
        // AllLine は revision 18 の `emit_frame16` が method 4 に置き換える（ここは revision 17 の規則の代わりの値）。
        MixChoice::AllFine | MixChoice::AllLine => METHOD_LZ_FINE,
        MixChoice::Auto => {
            if choose_mix(p1.min(p3) as u64, m as u64, literals as u64, raw_len as u64) {
                METHOD_LZ_MIX
            } else if p3 < p1 {
                METHOD_LZ_FINE
            } else {
                METHOD_LZ
            }
        }
    }
}

/// revision 16 の 1 segment を frame にして sink へ渡す（frame ごとに独立に method を選ぶ）。
fn emit_frame16(
    data: &[u8],
    layout: Layout,
    choice: MixChoice,
    k: usize,
    out: codec::SegOut,
    log: &mut Option<std::fs::File>,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let from = k * layout.segment;
    let raw = &data[from..(from + layout.segment).min(data.len())];
    let fine = out.fine.ok_or("LLZ1BLK missing the 16bit body")?;
    let mix = out.mix.ok_or("LLZ1BLK missing the mixed body")?;
    let prefix = raw_prefix(&out.raw, raw);
    if prefix.len() >= raw.len() {
        return sink(&frame(METHOD_STORED, raw, raw, layout.frame_rev));
    }
    let extra = prefix.len();
    let (p1, p3, m) = (
        effective_len(extra + out.plain.len(), raw.len()),
        effective_len(extra + fine.len(), raw.len()),
        effective_len(extra + mix.len(), raw.len()),
    );
    #[cfg(test)]
    TEST_WAVE_LITERALS.with(|v| v.borrow_mut().push((out.literals as u64, raw.len() as u64)));
    let method = pick_method16(choice, raw.len(), p1, p3, m, out.literals);
    let p4 = out
        .line
        .as_ref()
        .map(|b| effective_len(extra + b.len(), raw.len()));
    // revision 17 の規則で選んだ method の実効長 S17。
    let s17_len = match method {
        METHOD_LZ_MIX => m,
        METHOD_LZ_FINE => p3,
        _ => p1,
    };
    // revision 18：S17 より 0.3% 以上小さいときだけ method 4 に置き換える（`(S17 − p4) × 1000 ≥ 3 × S17`）。
    // 「全 method の最小」ではない（混合の 0.3% の条件で選んだ method を、僅かな差で覆さない。method 1〜3 の選択は
    // revision 17 と同じで、置き換えは S17 を必ず小さくする）。
    let line_wins = layout.line
        && match (choice, p4) {
            (MixChoice::AllLine, _) => true,
            (MixChoice::Auto, Some(p)) => choose_line(s17_len as u64, p as u64),
            _ => false,
        };
    let (method, body) = if line_wins {
        let b = out.line.ok_or("LLZ1BLK missing the line body")?;
        (METHOD_LZ_LINE, b)
    } else {
        match method {
            METHOD_LZ_MIX => (method, mix),
            METHOD_LZ_FINE => (method, fine),
            _ => (method, out.plain),
        }
    };
    let method = if (5..raw.len()).contains(&(extra + body.len())) {
        method
    } else {
        METHOD_STORED
    };
    if let Some(file) = log.as_mut() {
        use std::io::Write;
        // 書き込みの失敗は診断を捨てるだけで、符号化には影響させない。
        let s17 = s17_len;
        let p4 = p4.map_or_else(String::new, |p| p.to_string());
        let _ = writeln!(
            file,
            "frame={k} raw={} chunks={} lits={} p1={p1} p3={p3} m={m} method={method} s17={s17} p4={}",
            raw.len(),
            out.raw.count(),
            out.literals,
            p4
        );
    }
    if method == METHOD_STORED {
        sink(&frame(METHOD_STORED, raw, raw, layout.frame_rev))
    } else if prefix.is_empty() {
        sink(&frame(method, raw, &body, layout.frame_rev))
    } else {
        let mut payload = prefix;
        payload.extend_from_slice(&body);
        sink(&frame_with_flag(method, 1, raw, &payload, layout.frame_rev))
    }
}

fn raw_prefix(table: &codec::RawTable, raw: &[u8]) -> Vec<u8> {
    if table.is_empty() {
        return Vec::new();
    }
    let mut prefix = Vec::with_capacity(codec::RAW_TABLE_BYTES + table.count() * codec::RAW_CHUNK);
    prefix.extend_from_slice(&table.0);
    for (i, chunk) in raw.chunks(codec::RAW_CHUNK).enumerate() {
        if table.contains(i) {
            prefix.extend_from_slice(chunk);
        }
    }
    prefix
}

/// frame に入る body の「実効長」：LZ の body として格納できる長さ（5 以上、生データ長未満）ならその長さ、
/// そうでなければ無圧縮になるので生データ長。
fn effective_len(body_len: usize, raw_len: usize) -> usize {
    if (5..raw_len).contains(&body_len) {
        body_len
    } else {
        raw_len
    }
}

/// revision 18：frame を method 4（行の文脈）に置き換えるか。`s17` は revision 17 の規則で選んだ method の実効長、
/// `line` は method 4 の body の実効長（どちらも格納できなければ生データ長）。`line` が `s17` より 0.3% 以上小さいときだけ
/// 置き換える（`(s17 - line) × 1000 ≥ 3 × s17`）。置き換えは frame を必ず小さくするので、revision 17 より大きい frame は
/// 生まれない（「全 method の最小」にすると、混合の 0.3% の条件で選んだ method を僅かな差で覆し、復号の遅い method を
/// 増やす）。
pub fn choose_line(s17: u64, line: u64) -> bool {
    line < s17 && (s17 - line) * 1000 >= 3 * s17
}

/// wave を literal の混合ありで格納するか。`plain` は混合なし、`mix` は混合ありの実効長の wave 内の合計（byte）、
/// `literals` は wave 内の literal の数、`raw` は wave の生データ長（byte）。次の両方を満たすときだけ混合する。
///
/// - 混合で 0.3% 以上縮む（`(plain - mix) × 1000 ≥ 3 × plain`）。縮みが小さい wave は混合なしの速い復号にする。
/// - literal が生データ 8 byte あたり 1 個以下（`literals × 8 ≤ raw`）。混合の復号の費用は混合する literal の bit 数に
///   比例し（2026-11-15 の診断で 1 bit あたり約 5〜9ns、混合ありの展開は混合なしの 1.8〜2.6 倍）、literal が大半の
///   入力（アミノ酸配列など）では縮み（約 1.5%）に対して展開が 7-Zip の 3 倍を大きく超える。この上限で、混合して
///   よい bit の数を生データの byte 数以下に抑える。11 集合の wave の記録では、混合を選んだ wave の密度は
///   proteins 以外で 0.074 以下、proteins は 1 wave を除いて 0.23 以上で、上限 0.125 はその間にある
///   （experiments/khc/UNSEEN4_20261115.md）。
pub fn choose_mix(plain: u64, mix: u64, literals: u64, raw: u64) -> bool {
    mix < plain && (plain - mix) * 1000 >= 3 * plain && literals.saturating_mul(8) <= raw
}

/// 診断用の wave ごとの記録の出力先。cargo feature `llz-diag` を有効にしてビルドし、環境変数 `LLZ_WAVE_LOG` に
/// ファイル名があるときだけ書く。ライブラリの既定のビルドでは環境変数を読まず、何も書かない。
#[cfg(not(feature = "llz-diag"))]
fn wave_log() -> Option<std::fs::File> {
    None
}

#[cfg(feature = "llz-diag")]
fn wave_log() -> Option<std::fs::File> {
    let path = std::env::var_os("LLZ_WAVE_LOG")?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

// 試験用：wave ごとの literal の数（frame からは分からないので、選択の検算に使う）。sink と同じ呼び出し元の
// thread で記録する。
#[cfg(test)]
thread_local! {
    static TEST_WAVE_LITERALS: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 揃った wave（番号順の segment の符号化結果）の混合を選び、frame を番号順に sink へ渡す。
/// 無圧縮になる frame を除いて、wave 内の method はそろう。
fn emit_wave(
    data: &[u8],
    layout: Layout,
    choice: MixChoice,
    wave: &mut Vec<(usize, codec::SegOut)>,
    log: &mut Option<std::fs::File>,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let raw_of = |k: usize| {
        let from = k * layout.segment;
        &data[from..(from + layout.segment).min(data.len())]
    };
    let mut plain = 0u64;
    let mut mix = 0u64;
    let mut literals = 0u64;
    let mut raw_total = 0u64;
    for (k, out) in wave.iter() {
        let raw_len = raw_of(*k).len();
        plain += effective_len(out.plain.len(), raw_len) as u64;
        mix += effective_len(out.mix.as_ref().map_or(raw_len, Vec::len), raw_len) as u64;
        // 混合の復号の費用がかかるのは、混合ありの body を格納する frame だけ。無圧縮になる frame（乱数など）の
        // literal と生データ長は、密度に数えない。
        if out
            .mix
            .as_ref()
            .is_some_and(|m| (5..raw_len).contains(&m.len()))
        {
            literals += out.literals as u64;
            raw_total += raw_len as u64;
        }
    }
    #[cfg(test)]
    TEST_WAVE_LITERALS.with(|v| v.borrow_mut().push((literals, raw_total)));
    let use_mix = match choice {
        MixChoice::Auto => choose_mix(plain, mix, literals, raw_total),
        MixChoice::AllMix => true,
        MixChoice::AllPlain => false,
        // revision 15 の経路には来ない（`encode_blocks_choice` が拒否する）。
        MixChoice::AllFine | MixChoice::AllLine => false,
    };
    if let Some(file) = log.as_mut() {
        use std::io::Write;
        let first = wave.first().map_or(0, |(k, _)| *k);
        let lits: Vec<String> = wave.iter().map(|(_, o)| o.literals.to_string()).collect();
        // 書き込みの失敗は診断を捨てるだけで、符号化には影響させない。
        let _ = writeln!(
            file,
            "wave={} segments={} plain={plain} mix={mix} saving_permille={:.2} mixed={} literals={}",
            first / WAVE,
            wave.len(),
            if plain == 0 {
                0.0
            } else {
                (plain as f64 - mix as f64) * 1000.0 / plain as f64
            },
            u8::from(use_mix),
            lits.join(",")
        );
    }
    for (k, out) in wave.drain(..) {
        let raw = raw_of(k);
        let (body, method) = if use_mix {
            let body = out.mix.ok_or("LLZ1BLK missing the mixed body")?;
            (body, METHOD_LZ_MIX)
        } else {
            (out.plain, METHOD_LZ)
        };
        if (5..raw.len()).contains(&body.len()) {
            sink(&frame(method, raw, &body, layout.frame_rev))?;
        } else {
            sink(&frame(METHOD_STORED, raw, raw, layout.frame_rev))?;
        }
    }
    Ok(())
}

/// 長さの範囲を確かめずに frame を sink へ渡す（試験で小さな入力・小さな plan を使うため）。
fn encode_blocks_with(
    data: &[u8],
    threads: usize,
    layout: Layout,
    plan: &par::Plan,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<par::Stats, String> {
    // 診断用：cargo feature `llz-diag` を有効にしたビルドだけ、環境変数 `LLZ_MIX_CHOICE`（`plain`・`mix`・`fine`）で
    // wave（revision 16 は frame）ごとの選択を強制して書庫を作れる。`fine` は revision 16 のときだけ有効で、
    // revision 12〜15 では作成が失敗する（混合なしの経路と revision 14 の展開速度の比較などに使う）。
    // 既定のビルドでは環境変数を読まず、常に自動で選ぶ（ライブラリの出力が利用側の環境で変わらないようにする）。
    #[cfg(feature = "llz-diag")]
    let choice = match std::env::var("LLZ_MIX_CHOICE").as_deref() {
        Ok("plain") => MixChoice::AllPlain,
        Ok("mix") => MixChoice::AllMix,
        Ok("fine") => MixChoice::AllFine,
        Ok("line") => MixChoice::AllLine,
        _ => MixChoice::Auto,
    };
    #[cfg(not(feature = "llz-diag"))]
    let choice = MixChoice::Auto;
    encode_blocks_choice(data, threads, layout, plan, choice, sink)
}

/// 混合を使う形式の符号器の種類（revision 16 は 16bit literal の body も同時に作る 3 本、revision 15 は 2 本）。
fn mix_coding(layout: Layout) -> codec::Coding {
    if layout.fine {
        codec::Coding::Tri
    } else {
        codec::Coding::Dual
    }
}

/// `encode_blocks_with` と同じで、wave ごとの混合の選び方を指定できる（`layout.mix` の形式だけが選べる）。
fn encode_blocks_choice(
    data: &[u8],
    threads: usize,
    layout: Layout,
    plan: &par::Plan,
    choice: MixChoice,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<par::Stats, String> {
    if !matches!(
        layout,
        LAYOUT_12
            | LAYOUT_13
            | LAYOUT_14
            | LAYOUT_15
            | LAYOUT_16
            | LAYOUT_17
            | LAYOUT_18
            | LAYOUT_19
    ) {
        return Err("LLZ1BLK unknown layout".into());
    }
    if choice == MixChoice::AllFine && !layout.fine {
        return Err("LLZ1BLK fine choice needs revision 16 or later".into());
    }
    if choice == MixChoice::AllLine && !layout.line {
        return Err("LLZ1BLK line choice needs revision 18".into());
    }
    if data.len() >= u32::MAX as usize {
        return Err("LLZ1BLK entry exceeds 4GiB".into());
    }
    // 窓は file 長以下に抑える（木の大きさを決める。距離は常に形式の窓 `layout.window` 未満）。
    let window = encode_window(layout, data.len());
    let settings = codec::Settings {
        window,
        cut: CUT,
        nice: NICE,
        segment: layout.segment,
        wave: WAVE,
        near: layout.near,
        wide: layout.mix,
        // revision 18 は method 4 の body を常に作る（frame ごとに S17 と比べて置き換える）。
        coding: if layout.line {
            codec::Coding::Quad
        } else if layout.mix {
            mix_coding(layout)
        } else {
            codec::Coding::Single
        },
        raw: layout.raw,
    };
    let mut emitted = 0usize;
    // wave の最初の segment を、次の segment（または最後）が来るまで保留する（混合の選択は wave 単位）。
    let mut held: Vec<(usize, codec::SegOut)> = Vec::with_capacity(WAVE);
    let mut log = if layout.mix { wave_log() } else { None };
    let stats = par::encode_bodies(data, &settings, plan, threads, &mut |k, out| {
        if k != emitted {
            return Err("LLZ1BLK segment order".into());
        }
        emitted += 1;
        if !layout.mix {
            let from = k * layout.segment;
            let raw = &data[from..(from + layout.segment).min(data.len())];
            return if (5..raw.len()).contains(&out.plain.len()) {
                sink(&frame(METHOD_LZ, raw, &out.plain, layout.frame_rev))
            } else {
                sink(&frame(METHOD_STORED, raw, raw, layout.frame_rev))
            };
        }
        if layout.fine {
            // frame ごとに独立に method を選ぶので wave で保留しない。
            return emit_frame16(data, layout, choice, k, out, &mut log, sink);
        }
        held.push((k, out));
        // wave が揃った、または最後の segment（segment が奇数個なら最後の wave は 1 segment だけ）。
        if held.len() == WAVE || (k + 1) * layout.segment >= data.len() {
            emit_wave(data, layout, choice, &mut held, &mut log, sink)?;
        }
        Ok(())
    })?;
    if emitted != data.len().div_ceil(layout.segment) {
        return Err("LLZ1BLK segment count".into());
    }
    if let Some(file) = log.as_mut() {
        use std::io::Write;
        // 診断専用：この `stats` 行は revision 15・16 の `LLZ_WAVE_LOG` にも出る（出力 byte には影響しない）。
        // 診断（feature `llz-diag` で環境変数があるときだけ）：窓・置き場の上限と実測。置き場が上限に迫ると、
        // 早めの parse（early_parses）で並列度が落ちる（revision 17 の既知の欠点 (a)）。
        let _ = writeln!(
            file,
            "stats window={} pool_budget={} peak_pool_bytes={} early_parses={} batches={}",
            window, plan.pool_budget, stats.peak_pool_bytes, stats.early_parses, stats.batches
        );
    }
    Ok(stats)
}

/// frame 列を集めて返す（試験用。製品は `encode_file` の sink へ逐次渡す）。
#[cfg(test)]
fn encode_blocks(data: &[u8], threads: usize, layout: Layout) -> Result<Vec<Vec<u8>>, String> {
    let mut frames = Vec::new();
    encode_blocks_with(
        data,
        threads,
        layout,
        &plan_for(layout, threads, data.len()),
        &mut |f| {
            frames.push(f.to_vec());
            Ok(())
        },
    )?;
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec::sym::{NearSpec, Sym, encode as emit_symbols};

    /// revision 12・13 の segment 長（1MiB）。revision 14 の試験は `LAYOUT_14.segment` を使う。
    const SEGMENT: usize = 1 << 20;

    /// `sample(9MiB+12345)` を frame revision 4 で符号化した frame の基準（連結した長さと CRC32）。
    /// - 全混合の強制：payload（header を除く）の連結 CRC32 は、wave ごとの選択を足す前の revision 15
    ///   （1 本の符号器で全 segment を混合）の payload と同じ値。frame の長さと CRC32 も記録する。
    /// - 全混合なしの強制と自動：wave ごとの選択を足した revision 15 で記録した。
    const REV4_MIX_PAYLOAD_CRC: u32 = 0x43d8_ca85;
    const REV4_ALLMIX_GOLDEN: (usize, u32) = (896300, 0x7803_7fdd);
    const REV4_ALLPLAIN_GOLDEN: (usize, u32) = (896490, 0x87c2_42a6);
    const REV4_AUTO_GOLDEN: (usize, u32) = (896490, 0x87c2_42a6);
    /// 同じ入力を revision 16 で全 frame method 3 に強制した frame の基準（連結した長さと CRC32）。
    const REV5_ALLFINE_GOLDEN: (usize, u32) = (896503, 523578658);

    /// frame revision から形式を引く（試験の短縮）。
    fn lay(frame_rev: u16) -> Layout {
        match frame_rev {
            1 => LAYOUT_12,
            2 => LAYOUT_13,
            3 => LAYOUT_14,
            5 => LAYOUT_16,
            6 => LAYOUT_17,
            7 => LAYOUT_18,
            8 => LAYOUT_19,
            _ => LAYOUT_15,
        }
    }

    /// 決定的な疑似乱数で、長距離の重複を含むテキスト風データを作る。
    fn sample(len: usize) -> Vec<u8> {
        let words: Vec<&[u8]> = vec![
            b"alpha ",
            b"beta ",
            b"gamma ",
            b"delta ",
            b"<page>",
            b"</page>\n",
            b"the ",
            b"of ",
            b"compression ",
            b"archive ",
            b"0123456789",
            b"\n",
        ];
        let mut x = 0x1234_5678u32;
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            if x.is_multiple_of(97) && out.len() > 3 << 20 {
                // 遠い過去（約2〜3MiB前、別の wave）の断片を写し、長距離の一致を作る。
                let from = out.len() - (2 << 20) - (x as usize % (1 << 20));
                let piece: Vec<u8> = out[from..from + 200].to_vec();
                out.extend_from_slice(&piece);
            } else {
                out.extend_from_slice(words[x as usize % words.len()]);
            }
        }
        out.truncate(len);
        out
    }

    /// rep からわずかにずれた距離の一致が続くデータ。先頭は圧縮できない乱数で、その後は
    /// 約 100000 byte 前（±200）から 48 byte を写し、3 byte の乱数で区切る。距離が毎回少しずつ
    /// 違うので、通常の距離符号（約 17bit）より近傍符号（差の slot と下位 bit）が安い。
    fn jittered(len: usize) -> Vec<u8> {
        let mut x = 0x2468_ace1u32;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        let mut out: Vec<u8> = (0..200_000).map(|_| next() as u8).collect();
        while out.len() < len {
            let d = 100_000 + (next() % 400) as usize;
            let from = out.len() - d;
            let piece: Vec<u8> = out[from..from + 48].to_vec();
            out.extend_from_slice(&piece);
            for _ in 0..3 {
                out.push(next() as u8);
            }
        }
        out.truncate(len);
        out
    }

    /// file 全体を逐次に復号する（履歴は file 先頭から全部渡す）。
    fn decode_all(frames: &[Vec<u8>], len: usize, rev: u16) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        for (k, f) in frames.iter().enumerate() {
            let segment = lay(rev).segment;
            let expected = (len - k * segment).min(segment);
            let ws = wave_start(k, lay(rev));
            let raw = decode_frame(f, expected, k, &out[..ws], 0, lay(rev))?;
            out.extend_from_slice(&raw);
        }
        Ok(out)
    }

    /// wire CRC を付け直す（header や payload を書き換えた frame を構造検査まで届かせる）。
    fn reseal(frame: &mut [u8]) {
        let mut wire = Digest::new(CrcAlgorithm::Crc32IsoHdlc);
        wire.update(&frame[..24]);
        wire.update(&frame[28..]);
        let value = wire.finalize() as u32;
        frame[24..28].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn llz_round_trip_and_thread_independence() {
        // 6 block（3 wave）。debug の試験でも時間がかからない長さにする。
        let data = sample((5 << 20) + 12_345);
        for rev in [FRAME_REV_1, FRAME_REV_2] {
            let one = encode_blocks(&data, 1, lay(rev)).unwrap();
            let four = encode_blocks(&data, 4, lay(rev)).unwrap();
            assert_eq!(
                one, four,
                "frames must not depend on the thread count (rev {rev})"
            );
            assert_eq!(decode_all(&one, data.len(), rev).unwrap(), data);
            let total: usize = one.iter().map(Vec::len).sum();
            assert!(total < data.len() / 2, "sample should compress: {total}");
            // 同じ wave の2つ目の block は、wave 開始までの履歴だけで復号できる（並列復号の前提）。
            let k = 3;
            let ws = wave_start(k, lay(rev));
            let decoded = decode_all(&one[..k], k * SEGMENT, rev).unwrap();
            let raw = decode_frame(&one[k], SEGMENT, k, &decoded[..ws], 0, lay(rev)).unwrap();
            assert_eq!(raw, data[k * SEGMENT..(k + 1) * SEGMENT]);
            // 窓分だけ残した短い履歴でも復号できる。
            let hs = history_start(k, lay(rev));
            let raw = decode_frame(&one[k], SEGMENT, k, &decoded[hs..ws], hs, lay(rev)).unwrap();
            assert_eq!(raw, data[k * SEGMENT..(k + 1) * SEGMENT]);
            // block の列で渡しても同じ結果になる。
            let blocks: Vec<&[u8]> = decoded[..ws].chunks(SEGMENT).collect();
            let raw = decode_frame_blocks(&one[k], SEGMENT, k, &blocks, 0, lay(rev)).unwrap();
            assert_eq!(raw, data[k * SEGMENT..(k + 1) * SEGMENT]);
            // 履歴から block 0 を欠くと、block 0 を参照する一致は範囲外として拒否する。
            assert!(decode_frame_blocks(&one[k], SEGMENT, k, &blocks[1..], 1, lay(rev)).is_err());
        }
    }

    /// frame revision 1 の frame は、近傍符号を足す前の製品と byte 単位で同じ（回帰の基準）。
    /// 長さと CRC32 は、変更前の製品で `encode_blocks(sample(5MiB+12345), 1)` の frame を連結して記録した値。
    #[test]
    fn llz_rev1_frames_match_the_pre_near_baseline() {
        let data = sample((5 << 20) + 12_345);
        let all = encode_blocks(&data, 1, lay(FRAME_REV_1)).unwrap().concat();
        assert_eq!(all.len(), 504_020);
        assert_eq!(crc32(&all), 0x22d9_3d12);
    }

    /// frame revision 2 の frame は、frame revision 3（archive revision 14）を足す前の製品と byte 単位で同じ
    /// （回帰の基準）。値は変更前の製品で `encode_blocks(sample(5MiB+12345), 1, 2)` の frame を連結して記録した。
    #[test]
    fn llz_rev2_frames_match_the_pre_rev14_baseline() {
        let data = sample((5 << 20) + 12_345);
        let all = encode_blocks(&data, 1, lay(FRAME_REV_2)).unwrap().concat();
        assert_eq!(all.len(), 504_817);
        assert_eq!(crc32(&all), 0xd9d2_d5d3);
    }

    #[test]
    fn llz_near_codes_shrink_jittered_distances() {
        let data = jittered((1 << 20) + (1 << 19));
        let one = encode_blocks(&data, 1, lay(FRAME_REV_1)).unwrap();
        let two = encode_blocks(&data, 1, lay(FRAME_REV_2)).unwrap();
        let four = encode_blocks(&data, 4, lay(FRAME_REV_2)).unwrap();
        assert_eq!(
            two, four,
            "rev 2 frames must not depend on the thread count"
        );
        assert_eq!(decode_all(&one, data.len(), FRAME_REV_1).unwrap(), data);
        assert_eq!(decode_all(&two, data.len(), FRAME_REV_2).unwrap(), data);
        let rev1: usize = one.iter().map(Vec::len).sum();
        let rev2: usize = two.iter().map(Vec::len).sum();
        assert!(
            rev2 * 100 < rev1 * 99,
            "near codes should save at least 1%: rev1 {rev1}, rev2 {rev2}"
        );
        // frame の配置は同じで、header の frame revision だけが違う。
        assert_eq!(&two[0][8..10], &FRAME_REV_2.to_le_bytes());
        assert_eq!(&one[0][8..10], &FRAME_REV_1.to_le_bytes());
    }

    #[test]
    fn llz_rejects_corruption_and_missing_history() {
        let data = sample(6 << 20);
        for rev in [FRAME_REV_1, FRAME_REV_2] {
            let frames = encode_blocks(&data, 2, lay(rev)).unwrap();
            let k = 4;
            let decoded = decode_all(&frames[..k], k * SEGMENT, rev).unwrap();
            let ws = wave_start(k, lay(rev));
            // 履歴が足りない（base_start が後ろすぎる）と、範囲外参照として拒否する。
            let short = ws - (1 << 20);
            assert!(
                decode_frame(&frames[k], SEGMENT, k, &decoded[short..ws], short, lay(rev)).is_err()
            );
            // 履歴の終わりが wave 開始と合わなければ拒否する。
            assert!(decode_frame(&frames[k], SEGMENT, k, &decoded[..ws - 1], 0, lay(rev)).is_err());
            // payload を壊すと wire CRC で拒否する。
            let mut bad = frames[k].clone();
            let last = bad.len() - 1;
            bad[last] ^= 0x40;
            assert!(validate_frame(&bad, SEGMENT, lay(rev)).is_err());
            // 生データ長が違えば拒否する。
            assert!(validate_frame(&frames[k], SEGMENT - 1, lay(rev)).is_err());
            // 無圧縮 frame も正しく往復する。
            let raw = vec![7u8; 1000];
            let stored = frame(0, &raw, &raw, rev);
            assert_eq!(
                decode_frame(&stored, 1000, 0, &[], 0, lay(rev)).unwrap(),
                raw
            );
        }
    }

    /// archive revision と frame revision は 1 対 1（12 は 1、13 は 2）で、取り違えた frame は拒否する。
    #[test]
    fn llz_frame_revision_boundaries() {
        assert_eq!(layout_for(12), Some(LAYOUT_12));
        assert_eq!(layout_for(13), Some(LAYOUT_13));
        assert_eq!(layout_for(14), Some(LAYOUT_14));
        assert_eq!(layout_for(11), None);
        assert_eq!(layout_for(15), Some(LAYOUT_15));
        assert_eq!(layout_for(16), Some(LAYOUT_16));
        assert_eq!(layout_for(17), Some(LAYOUT_17));
        assert_eq!(layout_for(18), Some(LAYOUT_18));
        assert_eq!(layout_for(19), Some(LAYOUT_19));
        assert_eq!(layout_for(20), None);

        let data = jittered((1 << 20) + 5000);
        let rev1 = encode_blocks(&data, 1, lay(FRAME_REV_1)).unwrap();
        let rev2 = encode_blocks(&data, 1, lay(FRAME_REV_2)).unwrap();
        let expected = SEGMENT;
        assert_eq!(rev1[0][10], 1, "LZ frame");
        assert_eq!(rev2[0][10], 1, "LZ frame");
        assert!(validate_frame(&rev1[0], expected, lay(FRAME_REV_1)).is_ok());
        assert!(validate_frame(&rev2[0], expected, lay(FRAME_REV_2)).is_ok());
        assert!(validate_frame(&rev1[0], expected, lay(FRAME_REV_2)).is_err());
        assert!(validate_frame(&rev2[0], expected, lay(FRAME_REV_1)).is_err());
        // 無圧縮（method 0）の frame も同じ規則。
        let raw = vec![9u8; 500];
        let stored1 = frame(0, &raw, &raw, FRAME_REV_1);
        let stored2 = frame(0, &raw, &raw, FRAME_REV_2);
        assert!(validate_frame(&stored1, 500, lay(FRAME_REV_1)).is_ok());
        assert!(validate_frame(&stored2, 500, lay(FRAME_REV_2)).is_ok());
        assert!(validate_frame(&stored1, 500, lay(FRAME_REV_2)).is_err());
        assert!(validate_frame(&stored2, 500, lay(FRAME_REV_1)).is_err());
        // 未知の frame revision は書き手も読み手も拒否する。
        let unknown = Layout {
            frame_rev: 5,
            ..LAYOUT_14
        };
        assert!(encode_blocks(&data, 1, unknown).is_err());
        assert!(validate_frame(&rev2[0], expected, unknown).is_err());
        // frame revision 3 の形式は、frame revision 2 の frame を受け入れない（逆も同じ）。
        assert!(validate_frame(&rev2[0], expected, LAYOUT_14).is_err());
        let mut as3 = rev2[0].clone();
        as3[8..10].copy_from_slice(&FRAME_REV_3.to_le_bytes());
        reseal(&mut as3);
        assert!(validate_frame(&as3, expected, LAYOUT_13).is_err());
        assert!(validate_frame(&as3, expected, LAYOUT_14).is_ok());

        // frame revision を書き換えて wire CRC を付け直しても、期待する revision と合わなければ拒否する。
        // 書き換えた revision に合わせて復号しても、bit 列が違うので誤りとして落ちる（panic しない）。
        let mut as1 = rev2[0].clone();
        as1[8..10].copy_from_slice(&FRAME_REV_1.to_le_bytes());
        reseal(&mut as1);
        assert!(validate_frame(&as1, expected, lay(FRAME_REV_2)).is_err());
        assert!(decode_frame(&as1, expected, 0, &[], 0, lay(FRAME_REV_2)).is_err());
        assert!(decode_frame(&as1, expected, 0, &[], 0, lay(FRAME_REV_1)).is_err());
        let mut as2 = rev1[0].clone();
        as2[8..10].copy_from_slice(&FRAME_REV_2.to_le_bytes());
        reseal(&mut as2);
        assert!(validate_frame(&as2, expected, lay(FRAME_REV_1)).is_err());
        assert!(decode_frame(&as2, expected, 0, &[], 0, lay(FRAME_REV_1)).is_err());
        assert!(decode_frame(&as2, expected, 0, &[], 0, lay(FRAME_REV_2)).is_err());
    }

    /// frame revision 4（archive revision 15）の形式：frame revision 3 と同じ segment・長さ・wave の規則で、
    /// frame revision の取り違え（3 と 4、2 と 4、未知の 5）は書き手も読み手も拒否する。
    #[test]
    fn llz_rev4_frame_revision_boundaries() {
        assert_eq!(layout_for(15), Some(LAYOUT_15));
        assert_eq!(LAYOUT_15.segment, LAYOUT_14.segment);
        let (l14, l15) = (layout_for(14).unwrap(), layout_for(15).unwrap());
        assert!(l15.near && l15.mix && !l14.mix);
        let seg = LAYOUT_15.segment;
        let full = vec![5u8; seg];
        let stored4 = frame(0, &full, &full, FRAME_REV_4);
        let stored3 = frame(0, &full, &full, FRAME_REV_3);
        assert!(validate_frame(&stored4, seg, LAYOUT_15).is_ok());
        assert!(validate_frame(&stored3, seg, LAYOUT_15).is_err());
        assert!(validate_frame(&stored4, seg, LAYOUT_14).is_err());
        assert!(validate_frame(&stored4, seg, LAYOUT_13).is_err());
        // 長さの規則は frame revision 3 と同じ（端数の segment は可、期待値と違う長さ・segment 超過・空は不可）。
        let tail = &full[..1_234_567];
        assert!(validate_frame(&frame(0, tail, tail, FRAME_REV_4), tail.len(), LAYOUT_15).is_ok());
        assert!(validate_frame(&stored4, 1 << 20, LAYOUT_15).is_err());
        let over = vec![5u8; seg + 1];
        assert!(validate_frame(&frame(0, &over, &over, FRAME_REV_4), seg + 1, LAYOUT_15).is_err());
        assert!(validate_frame(&frame(0, &[], &[], FRAME_REV_4), 0, LAYOUT_15).is_err());
        assert_eq!(wave_start(3, LAYOUT_15), wave_start(3, LAYOUT_14));
        assert_eq!(history_start(20, LAYOUT_15), history_start(20, LAYOUT_14));
        // 未知の frame revision や、混合の有無と合わない組は、書き手も読み手も拒否する。
        let unknown = Layout {
            frame_rev: 5,
            ..LAYOUT_15
        };
        assert!(encode_blocks(&[0u8; 8], 1, unknown).is_err());
        assert!(validate_frame(&stored4, seg, unknown).is_err());
        let odd = Layout {
            mix: true,
            ..LAYOUT_14
        };
        assert!(encode_blocks(&[0u8; 8], 1, odd).is_err());

        // method byte：frame revision 4 だけが method 2（混合あり）を許し、method 3 以上はどの形式も許さない。
        // LZ の frame は payload が 5 以上かつ生データ長未満で、method 0 は payload が生データそのもの。
        let raw = vec![0u8; 1000];
        let body = [0u8; 100];
        for (layout, rev) in [
            (LAYOUT_12, FRAME_REV_1),
            (LAYOUT_13, FRAME_REV_2),
            (LAYOUT_14, FRAME_REV_3),
        ] {
            assert!(validate_frame(&frame(METHOD_LZ, &raw, &body, rev), 1000, layout).is_ok());
            assert!(
                validate_frame(&frame(METHOD_LZ_MIX, &raw, &body, rev), 1000, layout).is_err(),
                "method 2 is only for frame revision 4 (rev {rev})"
            );
            assert!(validate_frame(&frame(3, &raw, &body, rev), 1000, layout).is_err());
        }
        for method in [METHOD_LZ, METHOD_LZ_MIX] {
            assert!(
                validate_frame(&frame(method, &raw, &body, FRAME_REV_4), 1000, LAYOUT_15).is_ok()
            );
            // LZ の canonical：payload が 5 未満、または生データ長以上なら拒否する。
            assert!(
                validate_frame(
                    &frame(method, &raw, &[1, 2, 3], FRAME_REV_4),
                    1000,
                    LAYOUT_15
                )
                .is_err()
            );
            assert!(
                validate_frame(&frame(method, &raw, &raw, FRAME_REV_4), 1000, LAYOUT_15).is_err()
            );
        }
        for method in [3u8, 4, 255] {
            assert!(
                validate_frame(&frame(method, &raw, &body, FRAME_REV_4), 1000, LAYOUT_15).is_err()
            );
        }
        // method 0（無圧縮）は frame revision 4 でも payload が生データそのもの。
        assert!(
            validate_frame(
                &frame(METHOD_STORED, &raw, &raw, FRAME_REV_4),
                1000,
                LAYOUT_15
            )
            .is_ok()
        );
        assert!(
            validate_frame(
                &frame(METHOD_STORED, &raw, &body, FRAME_REV_4),
                1000,
                LAYOUT_15
            )
            .is_err()
        );
        // offset 11 の予約は 0 のまま。
        let mut reserved = frame(METHOD_LZ_MIX, &raw, &body, FRAME_REV_4);
        reserved[11] = 1;
        reseal(&mut reserved);
        assert!(validate_frame(&reserved, 1000, LAYOUT_15).is_err());
    }

    /// wave の混合の選択規則（0.3% 以上縮み、literal が生データ 8 byte あたり 1 個以下のときだけ混合する）と、
    /// frame に入る実効長の境界。
    #[test]
    fn llz_choose_mix_boundaries() {
        // 縮みの条件だけを見る（literal は 0）。
        let size = |plain, mix| choose_mix(plain, mix, 0, 8 << 20);
        // 縮まない・同じ・大きくなる・空は混合しない。
        assert!(!size(0, 0));
        assert!(!size(1000, 1000));
        assert!(!size(1000, 1001));
        // 0.3% ちょうどは混合する、1 byte 足りなければ混合しない。
        assert!(size(1_000_000, 997_000));
        assert!(!size(1_000_000, 997_001));
        assert!(size(1_000, 997));
        assert!(!size(1_000, 998));
        // 大きな値（8MiB）でも溢れない。
        let p = 8u64 << 20;
        assert!(size(p, 0));
        assert!(size(p, p - (p * 3).div_ceil(1000)));
        assert!(!size(p, p - (p * 3).div_ceil(1000) + 1));
        // literal の密度：生データ 8 byte あたり 1 個ちょうどは混合する、1 個多ければ混合しない。
        let raw = 8u64 << 20;
        assert!(choose_mix(1000, 900, raw / 8, raw));
        assert!(!choose_mix(1000, 900, raw / 8 + 1, raw));
        // 奇数長の最後の wave（生データ 12,345 byte）：8 × 1,543 = 12,344 ≤ 12,345、8 × 1,544 > 12,345。
        assert!(choose_mix(1000, 900, 1_543, 12_345));
        assert!(!choose_mix(1000, 900, 1_544, 12_345));
        // literal の数が極端でも溢れない（生データ長を超える literal 数は不正な値だが、混合しない側に倒れる）。
        assert!(!choose_mix(1000, 900, u64::MAX, raw));
        // 実効長：LZ の body として格納できる長さ（5 以上、生データ長未満）はそのまま、それ以外は生データ長。
        assert_eq!(effective_len(5, 100), 5);
        assert_eq!(effective_len(99, 100), 99);
        assert_eq!(effective_len(4, 100), 100);
        assert_eq!(effective_len(100, 100), 100);
        assert_eq!(effective_len(500, 100), 100);
        assert_eq!(effective_len(0, 100), 100);
    }

    /// 近傍符号の正規形に反する記号列を直接作り、wire CRC を付けた frame として復号器へ流す。
    /// byte の反転では wire CRC や生データ CRC で先に落ちるので、構造の検査はこの方法で確かめる。
    #[test]
    fn llz_rejects_noncanonical_near_symbols() {
        let lits =
            |n: usize| -> Vec<Sym> { (0..n).map(|i| Sym::Lit(b'a' + (i % 20) as u8)).collect() };
        let normal = |len, dist| Sym::Match {
            len,
            dist,
            near: None,
        };
        let near = |i, neg, g| Sym::Match {
            len: 2,
            dist: 0,
            near: Some(NearSpec { i, neg, g }),
        };
        // 符号を frame に包んで block `block` として復号する（raw は復号結果と一致しなくてよい）。
        // 失敗は一致の検査で起きるので、生データ長は十分大きい 4096 にする。
        let run =
            |syms: Vec<Sym>, block: usize, rev: u16, litmix: bool| -> Result<Vec<u8>, String> {
                let body = emit_symbols(&syms, block * SEGMENT, true, rev == FRAME_REV_4, litmix);
                let raw = vec![0u8; 4096];
                let method = if litmix { METHOD_LZ_MIX } else { METHOD_LZ };
                let f = frame(method, &raw, &body, rev);
                decode_frame(&f, 4096, block, &[], 0, lay(rev))
            };
        let err = |r: Result<Vec<u8>, String>, what: &str| {
            let e = r.expect_err(what);
            assert!(e.contains(what), "expected {what:?}, got {e:?}");
        };

        // frame revision 2（近傍符号）と 4（さらに slot 文脈 8 区分。method 1 は混合なし、method 2 は混合あり）の
        // 復号器は、同じ規則で拒否する。
        for (rev, litmix) in [
            (FRAME_REV_2, false),
            (FRAME_REV_4, false),
            (FRAME_REV_4, true),
        ] {
            // 別名の選択：初期 rep はすべて 0 なので、i=1 や i=3 は i=0 の別名。
            for i in [1, 3] {
                let mut s = lits(8);
                s.push(near(i, false, 0));
                err(run(s, 0, rev, litmix), "non-canonical near selector");
            }

            // 結果が更新前の rep と等しい距離（rep=[3,0,0,0]、i=0 から差 3 を引くと 0 で rep1 と等しい）。
            let mut s = lits(8);
            s.push(normal(2, 3));
            s.push(near(0, true, 2));
            err(run(s, 0, rev, litmix), "near distance equals a rep");

            // 負方向で rep 距離より大きい差（3 から差 4 を引くと 0 を下回る）。
            let mut s = lits(8);
            s.push(normal(2, 3));
            s.push(near(0, true, 3));
            err(run(s, 0, rev, litmix), "near distance below zero");

            // 出力位置以上の距離（pos=8 で距離 20）。
            let mut s = lits(8);
            s.push(near(0, false, 19));
            err(run(s, 0, rev, litmix), "distance beyond output");

            // 同じ wave の他 block を指す距離（block 1 の wave 開始は 0 で、block 1 の先頭より前は読めない）。
            let mut s = lits(8);
            s.push(normal(2, 3));
            s.push(near(0, false, 199));
            err(
                run(s, 1, rev, litmix),
                "match source outside the segment scope or window",
            );
        }

        // revision 1 の復号器は近傍の bit を読まないので、同じ記号列は別の意味になり、誤りとして落ちる。
        let mut s = lits(8);
        s.push(near(0, false, 19));
        assert!(run(s, 0, FRAME_REV_1, false).is_err());
    }

    /// 窓の外を指す近傍距離は拒否する（窓を小さくした復号器で直接確かめる）。
    #[test]
    fn llz_near_distance_outside_the_window_is_rejected() {
        let mut syms: Vec<Sym> = (0..6000).map(|i| Sym::Lit((i * 7 % 251) as u8)).collect();
        syms.push(Sym::Match {
            len: 2,
            dist: 4000,
            near: None,
        });
        syms.push(Sym::Match {
            len: 2,
            dist: 0,
            // rep0=4000 から差 200 で距離 4200（窓 4096 の外）。
            near: Some(NearSpec {
                i: 0,
                neg: false,
                g: 199,
            }),
        });
        let body = emit_symbols(&syms, 0, true, false, false);
        let scope = mf::Scope {
            end: 7000,
            seg_start: 0,
            wave_start: 0,
        };
        let base = codec::SliceBase {
            data: &[],
            start: 0,
        };
        let mut own = Vec::new();
        let e =
            codec::decode_segment::<true, false, 0, false>(&body, &base, &mut own, &scope, 4096)
                .unwrap_err();
        assert!(e.contains("outside the segment scope or window"), "{e}");
        // 窓を広げれば同じ記号列は窓の理由では拒否されない（窓の検査が効いていること）。
        let mut own = Vec::new();
        let e =
            codec::decode_segment::<true, false, 0, false>(&body, &base, &mut own, &scope, 8192);
        assert!(
            !matches!(e, Err(m) if m.contains("outside the segment scope or window")),
            "{e:?}"
        );
    }

    /// 正規形の近傍記号は復号できる（emitter と復号器の対照）。
    #[test]
    fn llz_valid_near_symbols_decode() {
        let text = b"abcdefghijklmnop";
        let mut syms: Vec<Sym> = text.iter().map(|&b| Sym::Lit(b)).collect();
        // 距離 15（16 byte 前）で 16 byte を写す。rep=[15,0,0,0]。
        syms.push(Sym::Match {
            len: 16,
            dist: 15,
            near: None,
        });
        // rep0=15 から正の差 3 -> 距離 18。
        syms.push(Sym::Match {
            len: 8,
            dist: 0,
            near: Some(NearSpec {
                i: 0,
                neg: false,
                g: 2,
            }),
        });
        // 更新前の rep=[18,15,0,0]。rep1=15 から負の差 4 -> 距離 11。
        syms.push(Sym::Match {
            len: 5,
            dist: 0,
            near: Some(NearSpec {
                i: 1,
                neg: true,
                g: 3,
            }),
        });
        // 更新前の rep=[11,18,15,0]。rep2=15 から正の差 17 -> 距離 32（slot 8、平坦な下位 bit を使う）。
        syms.push(Sym::Match {
            len: 6,
            dist: 0,
            near: Some(NearSpec {
                i: 2,
                neg: false,
                g: 16,
            }),
        });
        let mut want = text.to_vec();
        for (len, dist) in [(16usize, 15usize), (8, 18), (5, 11), (6, 32)] {
            for _ in 0..len {
                let b = want[want.len() - dist - 1];
                want.push(b);
            }
        }
        let body = emit_symbols(&syms, 0, true, false, false);
        let scope = mf::Scope {
            end: want.len(),
            seg_start: 0,
            wave_start: 0,
        };
        let base = codec::SliceBase {
            data: &[],
            start: 0,
        };
        let mut own = Vec::new();
        let window = LAYOUT_16.window;
        codec::decode_segment::<true, false, 0, false>(&body, &base, &mut own, &scope, window)
            .unwrap();
        assert_eq!(own, want);
        // frame revision 4 の method 1（slot 文脈 8 区分）・method 2（さらに literal の混合）でも、emitter と
        // 復号器は同じ記号列に戻る。
        let body = emit_symbols(&syms, 0, true, true, false);
        let mut own = Vec::new();
        codec::decode_segment::<true, true, 0, false>(&body, &base, &mut own, &scope, window)
            .unwrap();
        assert_eq!(own, want);
        let body = emit_symbols(&syms, 0, true, true, true);
        let mut own = Vec::new();
        codec::decode_segment::<true, true, 1, false>(&body, &base, &mut own, &scope, window)
            .unwrap();
        assert_eq!(own, want);
    }

    /// 長さの 8 区分（長さ-2 が 0、1、2、3、4〜5、6〜9、10〜21、22 以上）の一致を並べた記号列が、frame revision 4 の
    /// emitter と復号器で往復する。混合なしの復号器（frame revision 3）に渡すと、別の bit 列として誤りで落ちる。
    #[test]
    fn llz_rev4_symbols_round_trip_over_all_length_rows() {
        let text: Vec<u8> = (0..4000u32)
            .map(|i| ((i * 7 + i / 13) % 251) as u8)
            .collect();
        let mut syms: Vec<Sym> = text.iter().map(|&b| Sym::Lit(b)).collect();
        let mut want = text.clone();
        let lens = [2usize, 3, 4, 5, 6, 7, 8, 11, 12, 23, 24, 25, 100, 273];
        for (i, &len) in lens.iter().enumerate() {
            let dist = 300 + i * 37;
            syms.push(Sym::Match {
                len,
                dist: dist as u32,
                near: None,
            });
            for _ in 0..len {
                let byte = want[want.len() - dist - 1];
                want.push(byte);
            }
        }
        for litmix in [false, true] {
            let method = if litmix { METHOD_LZ_MIX } else { METHOD_LZ };
            let body = emit_symbols(&syms, 0, true, true, litmix);
            let f4 = frame(method, &want, &body, FRAME_REV_4);
            assert!(validate_frame(&f4, want.len(), LAYOUT_15).is_ok());
            assert_eq!(
                decode_frame(&f4, want.len(), 0, &[], 0, LAYOUT_15).unwrap(),
                want
            );
            // method を 1 と 2 で入れ替え（wire CRC は付け直す）ても、frame の構造は通るが、別の bit 列として
            // 誤りで拒否する（panic しない）。
            let other = if litmix { METHOD_LZ } else { METHOD_LZ_MIX };
            let swapped = frame(other, &want, &body, FRAME_REV_4);
            assert!(validate_frame(&swapped, want.len(), LAYOUT_15).is_ok());
            assert!(decode_frame(&swapped, want.len(), 0, &[], 0, LAYOUT_15).is_err());
        }
        // slot 文脈が 4 区分の記号列（frame revision 3 の bit 列）を frame revision 4 の method 1 として読む、
        // またその逆は拒否する。
        let body3 = emit_symbols(&syms, 0, true, false, false);
        let f3 = frame(METHOD_LZ, &want, &body3, FRAME_REV_3);
        assert_eq!(
            decode_frame(&f3, want.len(), 0, &[], 0, LAYOUT_14).unwrap(),
            want
        );
        let as4 = frame(METHOD_LZ, &want, &body3, FRAME_REV_4);
        assert!(decode_frame(&as4, want.len(), 0, &[], 0, LAYOUT_15).is_err());
        let body4 = emit_symbols(&syms, 0, true, true, false);
        let as3 = frame(METHOD_LZ, &want, &body4, FRAME_REV_3);
        assert!(decode_frame(&as3, want.len(), 0, &[], 0, LAYOUT_14).is_err());
    }

    /// frame revision 4 の payload を壊した frame（wire CRC は付け直す）は、panic せずに誤りとして返す
    /// （算術の溢れも debug の試験で panic として拾える）。壊した byte の位置・値と、途中で切った長さを変えて流す。
    #[test]
    fn llz_rev4_corrupted_payloads_are_rejected_without_panic() {
        let text: Vec<u8> = (0..6000u32)
            .map(|i| ((i * 31 + i / 7) % 253) as u8)
            .collect();
        let mut syms: Vec<Sym> = text.iter().map(|&b| Sym::Lit(b)).collect();
        let mut want = text.clone();
        for (i, len) in [2usize, 9, 30, 200, 5, 17, 273].into_iter().enumerate() {
            let dist = 500 + i * 101;
            syms.push(Sym::Match {
                len,
                dist: dist as u32,
                near: None,
            });
            for _ in 0..len {
                let byte = want[want.len() - dist - 1];
                want.push(byte);
            }
        }
        for litmix in [false, true] {
            let method = if litmix { METHOD_LZ_MIX } else { METHOD_LZ };
            let body = emit_symbols(&syms, 0, true, true, litmix);
            assert_eq!(
                decode_frame(
                    &frame(method, &want, &body, FRAME_REV_4),
                    want.len(),
                    0,
                    &[],
                    0,
                    LAYOUT_15
                )
                .unwrap(),
                want
            );
            let mut rejected = 0usize;
            let mut total = 0usize;
            let mut check = |payload: &[u8]| {
                total += 1;
                let f = frame(method, &want, payload, FRAME_REV_4);
                match decode_frame(&f, want.len(), 0, &[], 0, LAYOUT_15) {
                    Err(_) => rejected += 1,
                    Ok(raw) => assert_eq!(raw, want, "a decoded frame must equal the original"),
                }
            };
            for at in (0..body.len()).step_by(3) {
                for flip in [0x01u8, 0x80, 0xff] {
                    let mut broken = body.clone();
                    broken[at] ^= flip;
                    check(&broken);
                }
            }
            for cut in (5..body.len()).step_by(97) {
                check(&body[..cut]);
            }
            assert!(
                rejected * 2 > total,
                "most corrupted frames must be rejected (method {method}): {rejected}/{total}"
            );
        }
    }

    /// frame revision 3 の長さ規則：生データは 1..=4MiB（method 0 も可）。1MiB 形式との取り違えは拒否する。
    #[test]
    fn llz_rev3_frame_lengths() {
        let seg = LAYOUT_14.segment;
        assert_eq!(seg, 4 << 20);
        let full = vec![5u8; seg];
        let stored = frame(0, &full, &full, FRAME_REV_3);
        assert!(validate_frame(&stored, seg, LAYOUT_14).is_ok());
        // 端数の segment も可。
        let tail = &full[..1_234_567];
        assert!(validate_frame(&frame(0, tail, tail, FRAME_REV_3), tail.len(), LAYOUT_14).is_ok());
        // 期待値と違う長さ（4MiB の frame を 1MiB として読む）は拒否する。
        assert!(validate_frame(&stored, 1 << 20, LAYOUT_14).is_err());
        // segment を超える長さは期待値が合っていても拒否する。
        let over = vec![5u8; seg + 1];
        let over_frame = frame(0, &over, &over, FRAME_REV_3);
        assert!(validate_frame(&over_frame, seg + 1, LAYOUT_14).is_err());
        // 1MiB 形式（revision 12・13）は 4MiB の frame を受け入れず、frame revision も取り違えない。
        assert!(validate_frame(&stored, seg, LAYOUT_13).is_err());
        let narrow = frame(0, &full[..1 << 20], &full[..1 << 20], FRAME_REV_2);
        assert!(validate_frame(&narrow, 1 << 20, LAYOUT_14).is_err());
        // 空の segment は無い。
        assert!(validate_frame(&frame(0, &[], &[], FRAME_REV_3), 0, LAYOUT_14).is_err());
        // wave は 2 segment（8MiB）、履歴の下限は wave 開始の 64MiB 前。
        assert_eq!(wave_start(3, LAYOUT_14), 2 * seg);
        assert_eq!(wave_start(4, LAYOUT_14), 4 * seg);
        assert_eq!(history_start(3, LAYOUT_14), 0);
        assert_eq!(history_start(20, LAYOUT_14), 20 * seg - LAYOUT_14.window);
    }

    /// segment 4MiB の参照規則（記号列を直接作って確かめる。符号化は要らず debug でも軽い）。
    /// - 同じ wave の他 segment（4MiB 粒度）は参照できない。
    /// - wave 開始より前は、segment の境界をまたぐ参照も含めて、連続した slice の履歴と
    ///   segment の列の履歴で同じ結果になる。
    #[test]
    fn llz_rev3_reference_scope_uses_four_mib_segments() {
        let seg = LAYOUT_14.segment;
        let lits = || -> Vec<Sym> { (0..8).map(|i| Sym::Lit(b'a' + i as u8)).collect() };
        let expect_err = |syms: Vec<Sym>, block: usize, base: &[u8], base_start: usize| {
            let body = emit_symbols(&syms, block * seg, true, false, false);
            let raw = vec![0u8; 4096];
            let f = frame(1, &raw, &body, FRAME_REV_3);
            let e = decode_frame(&f, 4096, block, base, base_start, LAYOUT_14).unwrap_err();
            assert!(
                e.contains("match source outside the segment scope or window"),
                "{e}"
            );
        };
        let copy = |len: usize, dist: usize| Sym::Match {
            len,
            dist: dist as u32,
            near: None,
        };
        // 同じ wave の他 segment：segment 1（wave 開始は 0）が segment 0 の末尾を指す。
        let mut s = lits();
        s.push(copy(200, (seg + 8 - (seg - 100)) - 1));
        expect_err(s, 1, &[], 0);
        // segment 3（wave 開始は 8MiB）が同じ wave の segment 2 の中を指す（1MiB 粒度では別 wave の位置）。
        let history: Vec<u8> = (0..2 * seg).map(|i| (i * 7 % 251) as u8).collect();
        let mut s = lits();
        s.push(copy(200, (3 * seg + 8 - (2 * seg + 1000)) - 1));
        expect_err(s, 3, &history, 0);
        // wave 開始をまたぐ参照（8MiB の手前から 200 byte）も拒否する。
        let mut s = lits();
        s.push(copy(200, (3 * seg + 8 - (2 * seg - 100)) - 1));
        expect_err(s, 3, &history, 0);

        // segment 2 は wave 開始（8MiB）より前の 2 segment を読める。segment の境界（4MiB）をまたぐ参照を含む。
        let source = seg - 100;
        let mut s = lits();
        s.push(copy(200, (2 * seg + 8 - source) - 1));
        let mut want: Vec<u8> = (0..8).map(|i| b'a' + i as u8).collect();
        want.extend_from_slice(&history[source..source + 200]);
        let body = emit_symbols(&s, 2 * seg, true, false, false);
        let f = frame(1, &want, &body, FRAME_REV_3);
        assert!(f[10] == 1, "LZ frame");
        let by_slice = decode_frame(&f, want.len(), 2, &history, 0, LAYOUT_14).unwrap();
        assert_eq!(by_slice, want);
        let blocks: Vec<&[u8]> = history.chunks(seg).collect();
        let by_blocks = decode_frame_blocks(&f, want.len(), 2, &blocks, 0, LAYOUT_14).unwrap();
        assert_eq!(by_blocks, want);
        // 履歴の block が segment 長でなければ拒否する。
        let short: Vec<&[u8]> = history.chunks(seg - 1).collect();
        assert!(decode_frame_blocks(&f, want.len(), 2, &short, 0, LAYOUT_14).is_err());
        // 先頭の segment を欠く履歴（first=1）では、segment 0 を指す参照を拒否する。
        let mut s = lits();
        s.push(copy(200, (2 * seg + 8 - (seg - 100)) - 1));
        let body = emit_symbols(&s, 2 * seg, true, false, false);
        let f = frame(1, &want, &body, FRAME_REV_3);
        assert!(decode_frame_blocks(&f, want.len(), 2, &blocks[1..], 1, LAYOUT_14).is_err());
    }

    /// 小さな segment・探索単位・chunk で body を集める（置き場の途中解放を起こす試験用）。
    fn bodies_with(
        data: &[u8],
        threads: usize,
        plan: &par::Plan,
    ) -> Result<(Vec<Vec<u8>>, par::Stats), String> {
        let settings = codec::Settings {
            window: 256 << 10,
            cut: CUT,
            nice: NICE,
            segment: 64 << 10,
            wave: WAVE,
            near: true,
            wide: false,
            coding: codec::Coding::Single,
            raw: false,
        };
        let mut out = Vec::new();
        let stats = par::encode_bodies(data, &settings, plan, threads, &mut |k, b| {
            assert_eq!(k, out.len(), "bodies must arrive in segment order");
            assert!(b.mix.is_none(), "a single coder has no mixed body");
            out.push(b.plain);
            Ok(())
        })?;
        Ok((out, stats))
    }

    /// 1 segment の混合なし・混合ありの body。
    type DualBody = (Vec<u8>, Vec<u8>);

    /// 2 本の符号器（revision 15）の body（混合なし・あり）を集める。
    fn dual_bodies(
        data: &[u8],
        threads: usize,
        plan: &par::Plan,
    ) -> Result<(Vec<DualBody>, par::Stats), String> {
        let (all, stats) = coded_bodies(data, threads, plan, codec::Coding::Dual)?;
        let out = all
            .into_iter()
            .map(|(p, m, f)| {
                assert!(f.is_none(), "dual coder has no fine body");
                (p, m)
            })
            .collect();
        Ok((out, stats))
    }

    /// 混合ありの符号器の body（混合なし・あり・16bit の診断用）を集める。
    #[allow(clippy::type_complexity)]
    fn coded_bodies(
        data: &[u8],
        threads: usize,
        plan: &par::Plan,
        coding: codec::Coding,
    ) -> Result<(Vec<(Vec<u8>, Vec<u8>, Option<Vec<u8>>)>, par::Stats), String> {
        let settings = codec::Settings {
            window: 256 << 10,
            cut: CUT,
            nice: NICE,
            segment: 64 << 10,
            wave: WAVE,
            near: true,
            wide: true,
            coding,
            raw: false,
        };
        let mut out = Vec::new();
        let stats = par::encode_bodies(data, &settings, plan, threads, &mut |k, b| {
            assert_eq!(k, out.len(), "bodies must arrive in segment order");
            out.push((
                b.plain,
                b.mix.expect("a mixing coder has a mixed body"),
                b.fine,
            ));
            Ok(())
        })?;
        Ok((out, stats))
    }

    /// 行の中の位置の文脈つきの body（method 4）が、復号器の出力と元データに一致し、
    /// 他の 3 本の body は `Tri` と byte 一致する（文脈の符号器は parse と他の body に影響しない）。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "多数の符号化を繰り返すため debug では遅い。release で実行する"
    )]
    fn llz_line_bodies_round_trip() {
        let mut text = jittered((1 << 20) + 4321);
        // 行・空白・タブ・CR・LF を含む部分を混ぜる（文脈の全種類を通す）。
        for (i, b) in text.iter_mut().enumerate().skip(1000) {
            match i % 211 {
                0 => *b = b'\n',
                1 => *b = b'\t',
                2 => *b = b'\r',
                3..=9 => *b = b' ',
                _ => {}
            }
        }
        let plan = par::Plan {
            find_unit: 16 << 10,
            batch: 4,
            pool_budget: usize::MAX,
            chunk_matches: 1024,
        };
        for data in [sample((1 << 20) + 4321), text] {
            let (tri, _) = coded_bodies(&data, 4, &plan, codec::Coding::Tri).unwrap();
            let settings = codec::Settings {
                window: 256 << 10,
                cut: CUT,
                nice: NICE,
                segment: 64 << 10,
                wave: WAVE,
                near: true,
                wide: true,
                coding: codec::Coding::Quad,
                raw: false,
            };
            let mut lines: Vec<Vec<u8>> = Vec::new();
            let mut others = Vec::new();
            par::encode_bodies(&data, &settings, &plan, 4, &mut |k, b| {
                assert_eq!(k, lines.len());
                others.push((b.plain, b.mix.unwrap(), b.fine));
                lines.push(b.line.expect("the quad coder has a line body"));
                Ok(())
            })
            .unwrap();
            assert_eq!(others, tri, "method 1-3 bodies are unchanged");
            for (k, body) in lines.iter().enumerate() {
                let scope = codec::segment_scope(data.len(), 64 << 10, WAVE, k);
                let base = codec::SliceBase {
                    data: &data[..scope.wave_start],
                    start: 0,
                };
                let mut own = Vec::new();
                codec::decode_segment::<true, true, { codec::LIT_FINE }, true>(
                    body,
                    &base,
                    &mut own,
                    &scope,
                    256 << 10,
                )
                .unwrap();
                assert_eq!(own, data[scope.seg_start..scope.end], "segment {k}");
            }
        }
    }

    /// 診断用の 3 本目の符号器：plain・mix の body は `Dual` の body と thread 数・plan によらず byte 一致し、
    /// fine の body は plan によらず同じで、plain と違う segment がある。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "多数の符号化を繰り返すため debug では遅い。release で実行する"
    )]
    fn llz_tri_bodies_match_dual_and_do_not_depend_on_plan() {
        let data = sample((1 << 20) + 4321);
        let unlimited = par::Plan {
            find_unit: 16 << 10,
            batch: 4,
            pool_budget: usize::MAX,
            chunk_matches: 1024,
        };
        let (dual, _) = dual_bodies(&data, 4, &unlimited).unwrap();
        let (tri, _) = coded_bodies(&data, 4, &unlimited, codec::Coding::Tri).unwrap();
        assert_eq!(tri.len(), dual.len());
        for (k, (t, d)) in tri.iter().zip(&dual).enumerate() {
            assert_eq!((&t.0, &t.1), (&d.0, &d.1), "segment {k}");
            assert!(t.2.is_some(), "segment {k} has a fine body");
        }
        assert!(tri.iter().any(|t| t.2.as_ref() != Some(&t.0)));
        for (unit, batch, threads) in [(64 << 10, 1, 1), (32 << 10, 2, 2), (16 << 10, 3, 3)] {
            let plan = par::Plan {
                find_unit: unit,
                batch,
                ..unlimited
            };
            let (got, _) = coded_bodies(&data, threads, &plan, codec::Coding::Tri).unwrap();
            assert_eq!(got, tri, "unit {unit} batch {batch} threads {threads}");
        }
    }

    /// 2 本の符号器の body は、単相の符号器（slot 8 区分・混合なし）の body と、thread 数・batch・探索単位・
    /// 置き場の予算（途中解放を起こす極小の予算を含む）によらず同じ byte になる。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "多数の符号化を繰り返すため debug では遅い。release で実行する"
    )]
    fn llz_dual_bodies_do_not_depend_on_plan_or_threads() {
        let data = sample((1 << 20) + 4321);
        let unlimited = par::Plan {
            find_unit: 16 << 10,
            batch: 4,
            pool_budget: usize::MAX,
            chunk_matches: 1024,
        };
        let (reference, base) = dual_bodies(&data, 4, &unlimited).unwrap();
        assert_eq!(reference.len(), data.len().div_ceil(64 << 10));
        assert_eq!(base.early_parses, 0);
        for (unit, batch, threads) in [(64 << 10, 1, 1), (32 << 10, 2, 2), (16 << 10, 3, 3)] {
            let plan = par::Plan {
                find_unit: unit,
                batch,
                ..unlimited
            };
            let (got, _) = dual_bodies(&data, threads, &plan).unwrap();
            assert_eq!(
                got, reference,
                "unit {unit} batch {batch} threads {threads}"
            );
        }
        // 予算を小さくしていき、通った設定は同じ body で、途中解放が起きることを確かめる。
        let mut early = 0;
        let mut accepted = 0;
        for threads in [1usize, 3] {
            let growth = (16 << 10) * par::MAX_PAIRS * par::STORED_MATCH_BYTES
                + threads * 1024 * par::STORED_MATCH_BYTES;
            for step in 1..=12 {
                let plan = par::Plan {
                    pool_budget: growth + step * (192 << 10),
                    batch: 4,
                    ..unlimited
                };
                match dual_bodies(&data, threads, &plan) {
                    Ok((got, stats)) => {
                        assert_eq!(got, reference, "budget step {step} threads {threads}");
                        early += stats.early_parses;
                        accepted += 1;
                    }
                    Err(e) => assert!(e.contains("memory budget"), "{e}"),
                }
            }
        }
        assert!(accepted > 0 && early > 0, "{accepted} {early}");
    }

    /// 置き場の予算・batch・探索単位・thread 数は body の byte を変えない。予算を極小にして
    /// segment の完成前に途中解放を起こしても同じで、確保量は予算を超えない。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "多数の符号化を繰り返すため debug では遅い。release で実行する"
    )]
    fn llz_pool_budget_does_not_change_bodies() {
        let data = sample((2 << 20) + 4321);
        let unlimited = par::Plan {
            find_unit: 16 << 10,
            batch: 4,
            pool_budget: usize::MAX,
            chunk_matches: 1024,
        };
        let (reference, base) = bodies_with(&data, 4, &unlimited).unwrap();
        assert_eq!(reference.len(), data.len().div_ceil(64 << 10));
        assert_eq!(base.early_parses, 0);
        // 単位・batch・thread 数を変えても同じ。
        for (unit, batch, threads) in [(64 << 10, 1, 1), (32 << 10, 2, 2), (16 << 10, 3, 16)] {
            let plan = par::Plan {
                find_unit: unit,
                batch,
                ..unlimited
            };
            let (got, _) = bodies_with(&data, threads, &plan).unwrap();
            assert_eq!(
                got, reference,
                "unit {unit} batch {batch} threads {threads}"
            );
        }
        // 予算を小さくしていき、通った設定は同じ body で、確保量が予算以内であることを確かめる。
        let mut early = 0;
        let mut accepted = 0;
        for threads in [1usize, 4] {
            let growth = (16 << 10) * par::MAX_PAIRS * par::STORED_MATCH_BYTES
                + threads * 1024 * par::STORED_MATCH_BYTES;
            for step in 1..=24 {
                let budget = growth + step * (192 << 10);
                let plan = par::Plan {
                    pool_budget: budget,
                    batch: 4,
                    ..unlimited
                };
                match bodies_with(&data, threads, &plan) {
                    Ok((got, stats)) => {
                        assert_eq!(got, reference, "budget {budget} threads {threads}");
                        assert!(stats.peak_pool_bytes <= budget, "pool {stats:?} > {budget}");
                        early += stats.early_parses;
                        accepted += 1;
                    }
                    Err(e) => assert!(e.contains("memory budget"), "{e}"),
                }
            }
        }
        assert!(accepted > 0, "some budget must be large enough");
        assert!(early > 0, "a small budget must release segments early");
    }

    /// revision 14 の frame は thread 数（batch は min(thread, 4)）によらず同じ byte で、
    /// 連続して書き出した frame 列が一括の結果と一致する。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "9MiB を 4MiB segment で符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev14_frames_do_not_depend_on_threads() {
        let data = sample((9 << 20) + 12_345);
        let one = encode_blocks(&data, 1, LAYOUT_14).unwrap();
        for threads in [2usize, 4, 16] {
            assert_eq!(encode_blocks(&data, threads, LAYOUT_14).unwrap(), one);
        }
    }

    /// `encode_blocks` の出力 frame 列（連結）の CRC32 の基準値（revision 12〜17、thread 1・4・16 で同じ）。
    /// 一致置き場の表現など、出力 byte を変えない最適化が byte を変えていないことを守る。
    /// 値は置き場を 8B の `Match` で持つ版（2eafeef と同じ src）で記録した。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "9MiB を 18 回符号化するため debug では遅い。release で実行する"
    )]
    fn llz_encode_blocks_crc_is_pinned() {
        let data = sample((9 << 20) + 12_345);
        let pinned: [(&str, Layout, u32); 6] = [
            ("12", LAYOUT_12, 0x7874_ab79),
            ("13", LAYOUT_13, 0x0a3a_2ade),
            ("14", LAYOUT_14, 0x6d2b_f80e),
            ("15", LAYOUT_15, 0x87c2_42a6),
            ("16", LAYOUT_16, 0x5c29_478d),
            ("17", LAYOUT_17, 0xabec_b79e),
        ];
        let mut got = Vec::new();
        let mut bad = false;
        for (name, layout, want) in pinned {
            for threads in [1usize, 4, 16] {
                let frames = encode_blocks(&data, threads, layout).unwrap();
                let crc = crc32(&frames.concat());
                bad |= crc != want;
                got.push(format!("rev{name} t{threads} {crc:#010x}"));
            }
        }
        assert!(!bad, "{got:#?}");
    }

    /// frame revision 3 の往復：thread 数で frame の byte が変わらず、逐次の復号で元に戻る。
    /// 基準の値は archive revision 14 を足した製品で記録した（以後の変更で frame の byte が変わらないことを守る）。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "9MiB を 4MiB segment で符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev3_round_trip_and_thread_independence() {
        let data = sample((9 << 20) + 12_345);
        let one = encode_blocks(&data, 1, LAYOUT_14).unwrap();
        let four = encode_blocks(&data, 4, LAYOUT_14).unwrap();
        assert_eq!(one, four, "frames must not depend on the thread count");
        assert_eq!(one.len(), 3, "4MiB + 4MiB + the tail");
        assert_eq!(decode_all(&one, data.len(), FRAME_REV_3).unwrap(), data);
        for f in &one {
            assert_eq!(&f[8..10], &FRAME_REV_3.to_le_bytes());
        }
        // 同じ wave の 2 つ目（segment 1）は wave 開始（先頭）までの履歴だけで復号できる。
        let raw = decode_frame(&one[1], LAYOUT_14.segment, 1, &[], 0, LAYOUT_14).unwrap();
        assert_eq!(raw, data[LAYOUT_14.segment..2 * LAYOUT_14.segment]);
        // segment 2（次の wave）は、前の wave の 2 segment を履歴として復号する。
        let blocks: Vec<&[u8]> = data[..2 * LAYOUT_14.segment]
            .chunks(LAYOUT_14.segment)
            .collect();
        let tail = data.len() - 2 * LAYOUT_14.segment;
        let raw = decode_frame_blocks(&one[2], tail, 2, &blocks, 0, LAYOUT_14).unwrap();
        assert_eq!(raw, data[2 * LAYOUT_14.segment..]);
        // 窓分だけ残した履歴（ここでは全部）でも、segment の列と連続した slice で結果が同じ。
        let by_slice = decode_frame(
            &one[2],
            tail,
            2,
            &data[..2 * LAYOUT_14.segment],
            0,
            LAYOUT_14,
        )
        .unwrap();
        assert_eq!(by_slice, raw);
        let total: usize = one.iter().map(Vec::len).sum();
        assert!(total < data.len() / 2, "sample should compress: {total}");
        // frame の byte の基準（長さと CRC32）。par.rs などの変更で frame が変わらないことを守る。
        let all = one.concat();
        assert_eq!(all.len(), 900_001);
        assert_eq!(crc32(&all), 0x6d2b_f80e);
        // frame revision 3 の bit 列は frame revision 2 と同じなので、近傍符号を使う復号器だけが通る。
        let mut as2 = one[0].clone();
        as2[8..10].copy_from_slice(&FRAME_REV_2.to_le_bytes());
        reseal(&mut as2);
        assert!(validate_frame(&as2, LAYOUT_14.segment, LAYOUT_14).is_err());
    }

    #[test]
    fn llz_encoder_range() {
        assert!(encode_file(&[0u8; 1024], 1, lay(FRAME_REV_1), &mut |_| Ok(())).is_err());
        assert!(
            encode_file(
                &vec![0u8; (MIN_ENTRY - 1) as usize],
                1,
                lay(FRAME_REV_2),
                &mut |_| Ok(())
            )
            .is_err()
        );
        assert!(encode_file(&[0u8; 1024], 1, LAYOUT_14, &mut |_| Ok(())).is_err());
        assert!(encode_file(&[0u8; 1024], 1, LAYOUT_15, &mut |_| Ok(())).is_err());
    }

    /// 全 frame の連結の長さと CRC32（基準の値）。
    fn golden(frames: &[Vec<u8>]) -> (usize, u32) {
        let all = frames.concat();
        (all.len(), crc32(&all))
    }

    /// wave ごとの混合の選び方を指定して、frame 列を集める（試験用）。
    fn encode_choice(
        data: &[u8],
        threads: usize,
        layout: Layout,
        choice: MixChoice,
    ) -> Result<Vec<Vec<u8>>, String> {
        let mut frames = Vec::new();
        encode_blocks_choice(
            data,
            threads,
            layout,
            &plan_for(layout, threads, data.len()),
            choice,
            &mut |f| {
                frames.push(f.to_vec());
                Ok(())
            },
        )?;
        Ok(frames)
    }

    /// 文の写しの中に、ときどき文脈に沿った literal が混じる入力（literal は少ないが、混合で縮む）。
    fn sparse_literals(len: usize, seed: u32) -> Vec<u8> {
        let base = literal_heavy(1 << 16, seed);
        let mut x = seed ^ 0x9e37_79b9;
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let at = (x as usize >> 4) % (base.len() - 64);
            out.extend_from_slice(&base[at..at + 24 + (x as usize & 15)]);
            let prev = *out.last().unwrap();
            out.push(((prev as u32 * 31 + 17 + ((x >> 20) & 7) * 37) % 251) as u8);
        }
        out.truncate(len);
        out
    }

    /// wave ごとの、密度に数える literal の数と生データ長（1 回の parse で決まり、混合の選択に依らない）。
    fn wave_literals(data: &[u8], layout: Layout) -> Vec<(u64, u64)> {
        TEST_WAVE_LITERALS.with(|v| v.borrow_mut().clear());
        encode_choice(data, 1, layout, MixChoice::AllPlain).unwrap();
        TEST_WAVE_LITERALS.with(|v| v.take())
    }

    /// frame の実効長（LZ の frame は payload 長、無圧縮の frame は生データ長）。
    fn frame_effective_len(f: &[u8]) -> u64 {
        if f[10] == METHOD_STORED {
            field(f, 12) as u64
        } else {
            field(f, 16) as u64
        }
    }

    /// 次の byte が直前の byte と 6bit の乱数で決まる、literal ばかりの入力。1 byte が約 6bit の情報しか持たない
    /// ので 4 byte 以上の一致は偶然には起きにくく、直前 1 byte 全体の文脈を使う混合で縮む（LZMA の文脈は
    /// 直前 byte の上位 3bit だけ）。
    fn literal_heavy(len: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        let mut prev = 0u8;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                prev = ((prev as u32 * 31 + 17 + ((x >> 8) & 63) * 37) % 251) as u8;
                prev
            })
            .collect()
    }

    /// 縮まない乱数列。
    fn random_bytes(len: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 11) as u8
            })
            .collect()
    }

    /// frame revision 4 の往復：thread 数で frame の byte が変わらず、逐次の復号で元に戻る。
    /// 全混合の強制は、wave ごとの選択を足す前の revision 15 と payload が byte 一致する。
    /// 自動は wave ごとに、全混合・全混合なしの強制のどちらかと byte 一致する。基準の値は archive revision 15 の
    /// wave ごとの選択を足した製品で記録した（以後の変更で frame の byte が変わらないことを守る）。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "9MiB を 4MiB segment で符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev4_forced_modes_match_the_golden_and_auto_picks_per_wave() {
        let data = sample((9 << 20) + 12_345);
        let all_mix = encode_choice(&data, 1, LAYOUT_15, MixChoice::AllMix).unwrap();
        let all_plain = encode_choice(&data, 1, LAYOUT_15, MixChoice::AllPlain).unwrap();
        let auto = encode_blocks(&data, 1, LAYOUT_15).unwrap();
        for frames in [&all_mix, &all_plain, &auto] {
            assert_eq!(frames.len(), 3, "4MiB + 4MiB + the tail");
            for f in frames.iter() {
                assert_eq!(&f[8..10], &FRAME_REV_4.to_le_bytes());
            }
            assert_eq!(decode_all(frames, data.len(), FRAME_REV_4).unwrap(), data);
        }
        for f in &all_mix {
            assert_eq!(f[10], METHOD_LZ_MIX);
        }
        for f in &all_plain {
            assert_eq!(f[10], METHOD_LZ);
        }
        // 全混合の強制：payload の連結が、wave ごとの選択を足す前の revision 15（全 segment 混合）と同じ。
        let payloads: Vec<u8> = all_mix
            .iter()
            .flat_map(|f| f[HEADER..].iter().copied())
            .collect();
        assert_eq!(crc32(&payloads), REV4_MIX_PAYLOAD_CRC);
        assert_eq!(golden(&all_mix), REV4_ALLMIX_GOLDEN);
        assert_eq!(golden(&all_plain), REV4_ALLPLAIN_GOLDEN);
        assert_eq!(golden(&auto), REV4_AUTO_GOLDEN);
        // 自動：wave（segment 0・1、segment 2 だけ）ごとに、選んだ側と frame が byte 一致する。literal の数は
        // frame から分からないので、選択は wave の literal 数と同じ符号化で記録する `wave_literals` で求める。
        let literals = wave_literals(&data, LAYOUT_15);
        for (w, ks) in [vec![0usize, 1], vec![2]].into_iter().enumerate() {
            let plain: u64 = ks.iter().map(|&k| frame_effective_len(&all_plain[k])).sum();
            let mix: u64 = ks.iter().map(|&k| frame_effective_len(&all_mix[k])).sum();
            let (lits, raw) = literals[w];
            let chosen = if choose_mix(plain, mix, lits, raw) {
                &all_mix
            } else {
                &all_plain
            };
            for &k in &ks {
                assert_eq!(auto[k], chosen[k], "segment {k} (P {plain}, M {mix})");
            }
        }
        // thread 数（batch は min(thread, 4)）で frame の byte が変わらない。
        for threads in [3usize, 4] {
            assert_eq!(encode_blocks(&data, threads, LAYOUT_15).unwrap(), auto);
        }
        // 同じ wave の 2 つ目（segment 1）は wave 開始（先頭）までの履歴だけで復号できる。
        let raw = decode_frame(&auto[1], LAYOUT_15.segment, 1, &[], 0, LAYOUT_15).unwrap();
        assert_eq!(raw, data[LAYOUT_15.segment..2 * LAYOUT_15.segment]);
        // segment 2（次の wave）は、前の wave の 2 segment を履歴として復号する（segment の列でも slice でも同じ）。
        let blocks: Vec<&[u8]> = data[..2 * LAYOUT_15.segment]
            .chunks(LAYOUT_15.segment)
            .collect();
        let tail = data.len() - 2 * LAYOUT_15.segment;
        let raw = decode_frame_blocks(&auto[2], tail, 2, &blocks, 0, LAYOUT_15).unwrap();
        assert_eq!(raw, data[2 * LAYOUT_15.segment..]);
        let by_slice = decode_frame(
            &auto[2],
            tail,
            2,
            &data[..2 * LAYOUT_15.segment],
            0,
            LAYOUT_15,
        )
        .unwrap();
        assert_eq!(by_slice, raw);
        // frame revision 3 の復号器は frame revision 4 の frame を受け入れず、逆も同じ。
        let mut as3 = auto[0].clone();
        as3[8..10].copy_from_slice(&FRAME_REV_3.to_le_bytes());
        reseal(&mut as3);
        assert!(validate_frame(&as3, LAYOUT_15.segment, LAYOUT_15).is_err());
        assert!(
            decode_frame(&as3, LAYOUT_14.segment, 0, &[], 0, LAYOUT_14).is_err(),
            "a revision 4 bit stream is not a revision 3 bit stream"
        );
        // method を 1 と 2 で入れ替え（wire CRC は付け直す）た frame は、panic せずに誤りで拒否する。
        for (frames, other) in [(&all_plain, METHOD_LZ_MIX), (&all_mix, METHOD_LZ)] {
            let mut swapped = frames[0].clone();
            swapped[10] = other;
            reseal(&mut swapped);
            assert!(validate_frame(&swapped, LAYOUT_15.segment, LAYOUT_15).is_ok());
            assert!(decode_frame(&swapped, LAYOUT_15.segment, 0, &[], 0, LAYOUT_15).is_err());
        }
    }

    /// frame revision 5（archive revision 16）の形式：frame revision と method の組み合わせ・予約・長さの規則。
    #[test]
    fn llz_rev16_frame_revision_and_method_boundaries() {
        assert_eq!(layout_for(16), Some(LAYOUT_16));
        assert_eq!(layout_for(17), Some(LAYOUT_17));
        assert_eq!(layout_for(18), Some(LAYOUT_18));
        assert_eq!(layout_for(19), Some(LAYOUT_19));
        assert_eq!(layout_for(20), None);
        let (l15, l16) = (LAYOUT_15, LAYOUT_16);
        assert_eq!(l16.segment, l15.segment);
        assert!(l16.near && l16.mix && l16.fine && !l15.fine);
        let raw = vec![0u8; 1000];
        let body = [0u8; 100];
        // revision 16：method 0〜3 を許し、method 4 以上は拒否する。LZ の canonical は revision 15 と同じ。
        for method in [METHOD_LZ, METHOD_LZ_MIX, METHOD_LZ_FINE] {
            assert!(
                validate_frame(&frame(method, &raw, &body, FRAME_REV_5), 1000, LAYOUT_16).is_ok()
            );
            assert!(
                validate_frame(
                    &frame(method, &raw, &[1, 2, 3], FRAME_REV_5),
                    1000,
                    LAYOUT_16
                )
                .is_err()
            );
            assert!(
                validate_frame(&frame(method, &raw, &raw, FRAME_REV_5), 1000, LAYOUT_16).is_err()
            );
        }
        assert!(
            validate_frame(
                &frame(METHOD_STORED, &raw, &raw, FRAME_REV_5),
                1000,
                LAYOUT_16
            )
            .is_ok()
        );
        for method in [4u8, 5, 255] {
            assert!(
                validate_frame(&frame(method, &raw, &body, FRAME_REV_5), 1000, LAYOUT_16).is_err()
            );
        }
        // frame revision の取り違え：4 と 5 は互いに受け入れず、revision 15 は method 3 を拒否したまま。
        for method in [METHOD_STORED, METHOD_LZ, METHOD_LZ_MIX] {
            let (r, b) = if method == METHOD_STORED {
                (&raw[..], &raw[..])
            } else {
                (&raw[..], &body[..])
            };
            assert!(validate_frame(&frame(method, r, b, FRAME_REV_5), 1000, LAYOUT_15).is_err());
            assert!(validate_frame(&frame(method, r, b, FRAME_REV_4), 1000, LAYOUT_16).is_err());
            for layout in [LAYOUT_12, LAYOUT_13, LAYOUT_14] {
                assert!(validate_frame(&frame(method, r, b, FRAME_REV_5), 1000, layout).is_err());
            }
        }
        assert!(
            validate_frame(
                &frame(METHOD_LZ_FINE, &raw, &body, FRAME_REV_4),
                1000,
                LAYOUT_15
            )
            .is_err(),
            "revision 15 rejects method 3"
        );
        assert!(
            validate_frame(
                &frame(METHOD_LZ_FINE, &raw, &body, FRAME_REV_5),
                1000,
                LAYOUT_15
            )
            .is_err()
        );
        // 予約（offset 11 と 28..32）は 0 だけ。wire CRC を付け直しても拒否する。
        let good = frame(METHOD_LZ_FINE, &raw, &body, FRAME_REV_5);
        for at in [11usize, 28, 29, 30, 31] {
            let mut bad = good.clone();
            bad[at] = 1;
            reseal(&mut bad);
            assert!(
                validate_frame(&bad, 1000, LAYOUT_16).is_err(),
                "reserved {at}"
            );
        }
        // 長さの規則は revision 15 と同じ（端数の segment は可、期待値と違う長さ・segment 超過・空は不可）。
        let seg = LAYOUT_16.segment;
        let full = vec![5u8; seg];
        let stored = frame(METHOD_STORED, &full, &full, FRAME_REV_5);
        assert!(validate_frame(&stored, seg, LAYOUT_16).is_ok());
        assert!(validate_frame(&stored, 1 << 20, LAYOUT_16).is_err());
        let over = vec![5u8; seg + 1];
        assert!(
            validate_frame(
                &frame(METHOD_STORED, &over, &over, FRAME_REV_5),
                seg + 1,
                LAYOUT_16
            )
            .is_err()
        );
        assert!(
            validate_frame(&frame(METHOD_STORED, &[], &[], FRAME_REV_5), 0, LAYOUT_16).is_err()
        );
        // 未知の frame revision（7）は書き手も読み手も拒否する。
        let unknown = Layout {
            frame_rev: 7,
            ..LAYOUT_16
        };
        assert!(encode_blocks(&[0u8; 8], 1, unknown).is_err());
        assert!(validate_frame(&stored, seg, unknown).is_err());
        // revision 15 の形式で 16bit の選択（AllFine）を強制する経路は拒否する。
        assert!(encode_choice(&[0u8; 8], 1, LAYOUT_15, MixChoice::AllFine).is_err());
    }

    /// revision 16 の小さな入力（空・1 byte・短い入力）：どの選択でも往復し、短いものは無圧縮になる。
    #[test]
    fn llz_rev16_small_inputs_round_trip() {
        for len in [0usize, 1, 2, 5, 100, 5000] {
            let data = sample(len);
            for choice in [
                MixChoice::Auto,
                MixChoice::AllPlain,
                MixChoice::AllMix,
                MixChoice::AllFine,
            ] {
                let frames = encode_choice(&data, 1, LAYOUT_16, choice).unwrap();
                assert_eq!(frames.len(), len.div_ceil(LAYOUT_16.segment));
                assert_eq!(decode_all(&frames, len, FRAME_REV_5).unwrap(), data);
                for f in &frames {
                    assert_eq!(&f[8..10], &FRAME_REV_5.to_le_bytes());
                }
            }
        }
        let one = encode_choice(&[7u8], 1, LAYOUT_16, MixChoice::AllFine).unwrap();
        assert_eq!(one[0][10], METHOD_STORED);
    }

    /// method 3 の壊れた payload は panic せずに誤りで拒否する（bit 反転・切り詰め・全 0・全 0xFF）。
    #[test]
    fn llz_rev16_corrupted_fine_payloads_do_not_panic() {
        // literal の多い入力で、16bit の確率（一致byte文脈も）を使う payload を作る。
        let data = literal_heavy(300_000, 0x2468_1357);
        let frames = encode_choice(&data, 1, LAYOUT_16, MixChoice::AllFine).unwrap();
        assert_eq!(frames[0][10], METHOD_LZ_FINE);
        assert_eq!(
            decode_frame(&frames[0], data.len(), 0, &[], 0, LAYOUT_16).unwrap(),
            data
        );
        let payload = &frames[0][HEADER..];
        let mut rejected = 0;
        let mut x = 0x9e37_79b9u32;
        for _ in 0..200 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let mut bad = payload.to_vec();
            let at = x as usize % bad.len();
            bad[at] ^= 1 << (x >> 29);
            let f = frame(METHOD_LZ_FINE, &data, &bad, FRAME_REV_5);
            if decode_frame(&f, data.len(), 0, &[], 0, LAYOUT_16).is_err() {
                rejected += 1;
            }
        }
        assert!(rejected > 150, "{rejected}");
        for n in [5usize, 6, 100, payload.len() / 2, payload.len() - 1] {
            let f = frame(METHOD_LZ_FINE, &data, &payload[..n], FRAME_REV_5);
            assert!(decode_frame(&f, data.len(), 0, &[], 0, LAYOUT_16).is_err());
        }
        for fill in [0x00u8, 0xFF, 0x55] {
            let mut junk = vec![fill; 4000];
            junk[0] = 0;
            let f = frame(METHOD_LZ_FINE, &data, &junk, FRAME_REV_5);
            assert!(decode_frame(&f, data.len(), 0, &[], 0, LAYOUT_16).is_err());
        }
        // method を 1・2・3 で取り違えた frame は、構造は正しいので復号まで進み、誤りで拒否する。
        for other in [METHOD_LZ, METHOD_LZ_MIX] {
            let mut swapped = frames[0].clone();
            swapped[10] = other;
            reseal(&mut swapped);
            assert!(validate_frame(&swapped, data.len(), LAYOUT_16).is_ok());
            assert!(decode_frame(&swapped, data.len(), 0, &[], 0, LAYOUT_16).is_err());
        }
    }

    /// revision 16 の往復（複数 segment・segment 境界）：forced の plain・mix は revision 15 の frame と payload が
    /// byte 一致し、fine の frame は往復する。自動は frame ごとの規則（`pick_method16`）どおりに method を選び、
    /// thread 数で byte が変わらない。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "9MiB を 4MiB segment で符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev16_forced_modes_match_revision_15_and_auto_picks_per_frame() {
        let data = sample((9 << 20) + 12_345);
        let plain16 = encode_choice(&data, 1, LAYOUT_16, MixChoice::AllPlain).unwrap();
        let mix16 = encode_choice(&data, 1, LAYOUT_16, MixChoice::AllMix).unwrap();
        let fine16 = encode_choice(&data, 1, LAYOUT_16, MixChoice::AllFine).unwrap();
        TEST_WAVE_LITERALS.with(|v| v.borrow_mut().clear());
        let auto16 = encode_blocks(&data, 1, LAYOUT_16).unwrap();
        let lits = TEST_WAVE_LITERALS.with(|v| v.take());
        let plain15 = encode_choice(&data, 1, LAYOUT_15, MixChoice::AllPlain).unwrap();
        let mix15 = encode_choice(&data, 1, LAYOUT_15, MixChoice::AllMix).unwrap();
        for frames in [&plain16, &mix16, &fine16, &auto16] {
            assert_eq!(frames.len(), 3, "4MiB + 4MiB + the tail");
            for f in frames.iter() {
                assert_eq!(&f[8..10], &FRAME_REV_5.to_le_bytes());
            }
            assert_eq!(decode_all(frames, data.len(), FRAME_REV_5).unwrap(), data);
        }
        // forced plain・mix は revision 15 と payload が一致する（header の frame revision と wire CRC だけが違う）。
        for (k, (a, b)) in plain16.iter().zip(&plain15).enumerate() {
            assert_eq!(a[10], METHOD_LZ);
            assert_eq!(a[HEADER..], b[HEADER..], "plain segment {k}");
        }
        for (k, (a, b)) in mix16.iter().zip(&mix15).enumerate() {
            assert_eq!(a[10], METHOD_LZ_MIX);
            assert_eq!(a[HEADER..], b[HEADER..], "mix segment {k}");
        }
        let mix_payloads: Vec<u8> = mix16
            .iter()
            .flat_map(|f| f[HEADER..].iter().copied())
            .collect();
        assert_eq!(crc32(&mix_payloads), REV4_MIX_PAYLOAD_CRC);
        for f in &fine16 {
            assert_eq!(f[10], METHOD_LZ_FINE);
        }
        assert_eq!(golden(&fine16), REV5_ALLFINE_GOLDEN);
        // 自動：frame ごとに規則どおり（frame は選んだ強制と byte 一致する）。
        assert_eq!(lits.len(), 3);
        for k in 0..3 {
            let (p1, p3, m) = (
                frame_effective_len(&plain16[k]) as usize,
                frame_effective_len(&fine16[k]) as usize,
                frame_effective_len(&mix16[k]) as usize,
            );
            let raw = lits[k].1 as usize;
            let want = pick_method16(MixChoice::Auto, raw, p1, p3, m, lits[k].0 as usize);
            let source = match want {
                METHOD_LZ_MIX => &mix16[k],
                METHOD_LZ_FINE => &fine16[k],
                _ => &plain16[k],
            };
            assert_eq!(&auto16[k], source, "segment {k} (P1 {p1}, P3 {p3}, M {m})");
        }
        // thread 数（batch は min(thread, 4)）で frame の byte が変わらない。
        for threads in [3usize, 4] {
            assert_eq!(encode_blocks(&data, threads, LAYOUT_16).unwrap(), auto16);
            assert_eq!(
                encode_choice(&data, threads, LAYOUT_16, MixChoice::AllFine).unwrap(),
                fine16
            );
        }
        // 同じ wave の 2 つ目は wave 開始（先頭）までの履歴だけで復号でき、frame ごとに method が違ってもよい。
        let raw = decode_frame(&fine16[1], LAYOUT_16.segment, 1, &[], 0, LAYOUT_16).unwrap();
        assert_eq!(raw, data[LAYOUT_16.segment..2 * LAYOUT_16.segment]);
        // 次の wave（segment 2）は前の wave の 2 segment を履歴として、segment の列でも slice でも同じに復号する。
        let blocks: Vec<&[u8]> = data[..2 * LAYOUT_16.segment]
            .chunks(LAYOUT_16.segment)
            .collect();
        let tail = data.len() - 2 * LAYOUT_16.segment;
        let raw = decode_frame_blocks(&fine16[2], tail, 2, &blocks, 0, LAYOUT_16).unwrap();
        assert_eq!(raw, data[2 * LAYOUT_16.segment..]);
        // method を入れ替えた frame（wire CRC は付け直す）は誤りで拒否する。
        for (frames, other) in [
            (&fine16, METHOD_LZ),
            (&fine16, METHOD_LZ_MIX),
            (&plain16, METHOD_LZ_FINE),
            (&mix16, METHOD_LZ_FINE),
        ] {
            let mut swapped = frames[0].clone();
            swapped[10] = other;
            reseal(&mut swapped);
            assert!(decode_frame(&swapped, LAYOUT_16.segment, 0, &[], 0, LAYOUT_16).is_err());
        }
    }

    /// revision 16 の segment 境界（4MiB-1・4MiB・4MiB+1）と、literal ばかりの入力（一致byte文脈も働く）の往復。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "4MiB の segment を符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev16_segment_boundaries_and_literal_heavy_round_trip() {
        let seg = LAYOUT_16.segment;
        let base = sample(seg + 1);
        for len in [seg - 1, seg, seg + 1] {
            let data = &base[..len];
            for choice in [MixChoice::Auto, MixChoice::AllFine, MixChoice::AllMix] {
                let frames = encode_choice(data, 2, LAYOUT_16, choice).unwrap();
                assert_eq!(frames.len(), len.div_ceil(seg));
                assert_eq!(decode_all(&frames, len, FRAME_REV_5).unwrap(), data);
            }
        }
        let data = literal_heavy(5 << 20, 0x0f1e_2d3c);
        let fine = encode_choice(&data, 3, LAYOUT_16, MixChoice::AllFine).unwrap();
        assert_eq!(decode_all(&fine, data.len(), FRAME_REV_5).unwrap(), data);
        let auto = encode_blocks(&data, 1, LAYOUT_16).unwrap();
        assert_eq!(decode_all(&auto, data.len(), FRAME_REV_5).unwrap(), data);
        // literal ばかりの入力では、16bit の確率のほうが混合なしより小さい。
        let plain = encode_choice(&data, 1, LAYOUT_16, MixChoice::AllPlain).unwrap();
        let sum = |frames: &[Vec<u8>]| frames.iter().map(|f| frame_effective_len(f)).sum::<u64>();
        assert!(sum(&fine) < sum(&plain), "{} {}", sum(&fine), sum(&plain));
        // 乱数は 3 本とも格納できず、全 frame が無圧縮になる。
        let noise = random_bytes(seg + 777, 5);
        let frames = encode_blocks(&noise, 1, LAYOUT_16).unwrap();
        assert!(frames.iter().all(|f| f[10] == METHOD_STORED));
        assert_eq!(
            decode_all(&frames, noise.len(), FRAME_REV_5).unwrap(),
            noise
        );
    }

    /// wave の選択の端の場合：literal が少なく混合で縮む wave は混合、長い一致ばかりの wave と literal ばかりの
    /// wave は混合なし（method が 2 と 1 の両方が現れる）。segment が奇数個で最後の wave が 1 segment、wave の片方が無圧縮のときも、frame は
    /// 強制した結果の wave 単位の組み合わせと byte 一致し、復号で元に戻る。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "13MiB を 4MiB segment で符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev4_wave_choice_edge_cases() {
        // wave 0：写しの中に literal が約 5% 混じる 8MiB（密度は上限 1/8 未満で、混合で大きく縮む）。wave 1：
        // wave 0 の写し 4MiB と 1MiB（literal がほとんど無く、混合しても縮みはしきい値に届かない）。segment は
        // 4 つで、最後の wave は 2 segment。
        let mut data = sparse_literals(8 << 20, 0x1357_9bdf);
        let copy_a = data[..4 << 20].to_vec();
        let copy_b = data[4 << 20..5 << 20].to_vec();
        data.extend_from_slice(&copy_a);
        data.extend_from_slice(&copy_b);
        let all_mix = encode_choice(&data, 3, LAYOUT_15, MixChoice::AllMix).unwrap();
        let all_plain = encode_choice(&data, 3, LAYOUT_15, MixChoice::AllPlain).unwrap();
        let auto = encode_blocks(&data, 3, LAYOUT_15).unwrap();
        assert_eq!(auto.len(), 4);
        let methods: Vec<u8> = auto.iter().map(|f| f[10]).collect();
        assert_eq!(
            methods,
            [METHOD_LZ_MIX, METHOD_LZ_MIX, METHOD_LZ, METHOD_LZ],
            "wave 0 mixes, wave 1 does not"
        );
        for (k, f) in auto.iter().enumerate() {
            let source = if k < 2 { &all_mix } else { &all_plain };
            assert_eq!(*f, source[k], "segment {k}");
        }
        for frames in [&all_mix, &all_plain, &auto] {
            assert_eq!(decode_all(frames, data.len(), FRAME_REV_4).unwrap(), data);
        }

        // 奇数個（3 segment）：最後の wave は 1 segment だけで、wave の選択はその 1 segment で決まる。
        // 長い一致ばかりの 1 segment と literal ばかりの 1 segment（密度が上限を超える）は混合しない。literal が
        // 少なく混合で縮む 1 segment は混合する。
        let odd = &data[..(8 << 20) + (1 << 20)];
        let auto_odd = encode_blocks(odd, 1, LAYOUT_15).unwrap();
        assert_eq!(
            auto_odd.iter().map(|f| f[10]).collect::<Vec<_>>(),
            [METHOD_LZ_MIX, METHOD_LZ_MIX, METHOD_LZ]
        );
        assert_eq!(decode_all(&auto_odd, odd.len(), FRAME_REV_4).unwrap(), odd);
        for (tail, last) in [
            (literal_heavy(1 << 20, 0x7777_1234), METHOD_LZ),
            (sparse_literals(1 << 20, 0x7777_1234), METHOD_LZ_MIX),
        ] {
            let mut odd_tail = data[..8 << 20].to_vec();
            odd_tail.extend_from_slice(&tail);
            let auto_odd = encode_blocks(&odd_tail, 1, LAYOUT_15).unwrap();
            assert_eq!(
                auto_odd.iter().map(|f| f[10]).collect::<Vec<_>>(),
                [METHOD_LZ_MIX, METHOD_LZ_MIX, last]
            );
            assert_eq!(
                decode_all(&auto_odd, odd_tail.len(), FRAME_REV_4).unwrap(),
                odd_tail
            );
        }

        // wave の片方が無圧縮（縮まない乱数 4MiB）：その frame は method 0 のまま、もう片方は選んだ method。
        let mut stored_first = random_bytes(4 << 20, 0x2468_ace1);
        // 無圧縮の frame の literal は密度に数えないので、もう片方だけで混合を選ぶ。
        stored_first.extend_from_slice(&sparse_literals(4 << 20, 0x0bad_f00d));
        let auto_stored = encode_blocks(&stored_first, 2, LAYOUT_15).unwrap();
        assert_eq!(auto_stored.len(), 2);
        assert_eq!(auto_stored[0][10], METHOD_STORED);
        assert_eq!(auto_stored[1][10], METHOD_LZ_MIX);
        assert_eq!(
            decode_all(&auto_stored, stored_first.len(), FRAME_REV_4).unwrap(),
            stored_first
        );
    }

    /// revision 16 の規則 B（`pick_method16`）の各枝を、値を組み立てて直接確かめる（raw は 1000 byte）。
    #[test]
    fn pick_method16_covers_every_branch() {
        let auto = |p1, p3, m, literals| pick_method16(MixChoice::Auto, 1000, p1, p3, m, literals);
        // 混合が F = min(P1, P3) より 0.3% 以上縮み、literal 密度が上限（raw の 1/8）以下：method 2。
        assert_eq!(auto(800, 790, 700, 100), METHOD_LZ_MIX);
        assert_eq!(auto(800, 790, 700, 125), METHOD_LZ_MIX, "density = 1/8");
        // 密度の上限を超えると混合は退けられ、16bit が小さければ method 3、同じか大きければ method 1。
        assert_eq!(auto(800, 790, 700, 126), METHOD_LZ_FINE);
        assert_eq!(auto(800, 800, 700, 126), METHOD_LZ);
        assert_eq!(auto(800, 810, 700, 126), METHOD_LZ);
        // 混合が 16bit 以上なら混合しない（同値を含む）。
        assert_eq!(auto(800, 700, 700, 100), METHOD_LZ_FINE);
        assert_eq!(auto(800, 700, 750, 100), METHOD_LZ_FINE);
        assert_eq!(auto(800, 800, 800, 100), METHOD_LZ);
        // 混合の縮みが 0.3% に届かないと混合しない。
        assert_eq!(auto(800, 800, 798, 100), METHOD_LZ, "0.25% shrink");
        assert_eq!(auto(800, 790, 798, 100), METHOD_LZ_FINE);
        assert_eq!(auto(1000, 1000, 997, 100), METHOD_LZ_MIX, "0.3% shrink");
        // 縮みは F = min(P1, P3) に対して数える：P1 に対しては 10% 縮むが 16bit に対しては 0.2% なので混合しない。
        assert_eq!(auto(1000, 900, 898, 100), METHOD_LZ_FINE, "0.22% of F");
        assert_eq!(auto(1000, 900, 897, 100), METHOD_LZ_MIX, "0.33% of F");
        // P3 > P1 のときの F は P1。
        assert_eq!(auto(900, 1000, 897, 100), METHOD_LZ_MIX, "0.33% of P1");
        assert_eq!(auto(900, 1000, 898, 100), METHOD_LZ, "0.22% of P1");
        // P3 == P1 は method 1、P3 < P1 は method 3、P3 > P1 は method 1。
        assert_eq!(auto(800, 800, 900, 100), METHOD_LZ);
        assert_eq!(auto(800, 799, 900, 100), METHOD_LZ_FINE);
        assert_eq!(auto(800, 801, 900, 100), METHOD_LZ);
        // 格納できない body の実効長は生データ長：3 本とも格納できなければ method 1（frame は無圧縮になる）。
        assert_eq!(auto(1000, 1000, 1000, 0), METHOD_LZ);
        // 16bit だけ格納できれば method 3、混合だけ格納できれば method 2。
        assert_eq!(auto(1000, 900, 1000, 0), METHOD_LZ_FINE);
        assert_eq!(auto(1000, 1000, 900, 100), METHOD_LZ_MIX);
        assert_eq!(auto(1000, 1000, 900, 200), METHOD_LZ);
        // 強制の選択は値によらない。
        for (choice, expected) in [
            (MixChoice::AllPlain, METHOD_LZ),
            (MixChoice::AllMix, METHOD_LZ_MIX),
            (MixChoice::AllFine, METHOD_LZ_FINE),
        ] {
            assert_eq!(pick_method16(choice, 1000, 800, 790, 700, 100), expected);
            assert_eq!(pick_method16(choice, 1000, 1000, 1000, 1000, 900), expected);
        }
    }

    /// frame revision 6（archive revision 17）の形式：revision 16 と同じ segment・符号で、frame revision と窓だけが違う。
    /// 17 と 16 の取り違え、frame revision の書き換えは拒否する。窓だけ・frame revision だけを変えた形式は、
    /// 書き手は拒否し、読み手は `layout_for` がその layout を作らない。
    #[test]
    fn llz_rev17_format_boundaries() {
        assert_eq!(layout_for(17), Some(LAYOUT_17));
        assert_eq!(layout_for(18), Some(LAYOUT_18));
        assert_eq!(layout_for(19), Some(LAYOUT_19));
        assert_eq!(layout_for(20), None);
        let (l16, l17) = (LAYOUT_16, LAYOUT_17);
        assert_eq!(l17.segment, l16.segment);
        assert!(l17.near && l17.mix && l17.fine);
        assert_eq!((l16.frame_rev, l17.frame_rev), (FRAME_REV_5, FRAME_REV_6));
        assert_eq!((l16.window, l17.window), (64 << 20, 128 << 20));
        for layout in [LAYOUT_12, LAYOUT_13, LAYOUT_14, LAYOUT_15, LAYOUT_16] {
            assert_eq!(layout.window, 64 << 20);
        }
        let raw = vec![0u8; 1000];
        let body = [0u8; 100];
        for method in [METHOD_STORED, METHOD_LZ, METHOD_LZ_MIX, METHOD_LZ_FINE] {
            let b: &[u8] = if method == METHOD_STORED { &raw } else { &body };
            let f6 = frame(method, &raw, b, FRAME_REV_6);
            let f5 = frame(method, &raw, b, FRAME_REV_5);
            assert!(
                validate_frame(&f6, 1000, LAYOUT_17).is_ok(),
                "method {method}"
            );
            assert!(
                validate_frame(&f5, 1000, LAYOUT_17).is_err(),
                "16 frame in 17"
            );
            assert!(
                validate_frame(&f6, 1000, LAYOUT_16).is_err(),
                "17 frame in 16"
            );
            // frame revision を 6 から 5・7・4 へ書き換え（wire CRC は付け直す）ても、revision 17 は拒否する。
            for rev in [4u16, 5, 7] {
                let mut moved = f6.clone();
                moved[8..10].copy_from_slice(&rev.to_le_bytes());
                reseal(&mut moved);
                assert!(
                    validate_frame(&moved, 1000, LAYOUT_17).is_err(),
                    "rev {rev}"
                );
            }
        }
        for method in [4u8, 5, 255] {
            assert!(
                validate_frame(&frame(method, &raw, &body, FRAME_REV_6), 1000, LAYOUT_17).is_err()
            );
        }
        // 窓だけ、または frame revision だけを変えた形式は、書き手は拒否する。読み手は `layout_for` がその layout を作らない。
        let stored = frame(METHOD_STORED, &raw, &raw, FRAME_REV_6);
        for unknown in [
            Layout {
                window: 128 << 20,
                ..LAYOUT_16
            },
            Layout {
                frame_rev: FRAME_REV_6,
                ..LAYOUT_16
            },
            Layout {
                window: 64 << 20,
                ..LAYOUT_17
            },
            Layout {
                frame_rev: 7,
                ..LAYOUT_17
            },
        ] {
            assert!(encode_blocks(&[0u8; 8], 1, unknown).is_err());
            assert!(encode_choice(&[0u8; 8], 1, unknown, MixChoice::AllFine).is_err());
        }
        let seven = Layout {
            frame_rev: 7,
            ..LAYOUT_17
        };
        assert!(validate_frame(&stored, 1000, seven).is_err());
        // 16bit の選択（AllFine）は revision 17 でも使える。
        assert!(encode_choice(&[0u8; 8], 1, LAYOUT_17, MixChoice::AllFine).is_ok());
        // wave と履歴の下限は窓 128MiB に従う。
        let seg = LAYOUT_17.segment;
        assert_eq!(wave_start(40, LAYOUT_17), wave_start(40, LAYOUT_16));
        assert_eq!(history_start(40, LAYOUT_17), 40 * seg - (128 << 20));
        assert_eq!(history_start(20, LAYOUT_17), 0);
        assert_eq!(history_start(40, LAYOUT_16), 40 * seg - (64 << 20));
    }

    /// revision 17 の body は revision 16 と bit 列が同じで、header の frame revision と wire CRC だけが違い、
    /// thread 数によらず同じ byte になる（窓が file 長以下なので、小さな入力では符号化の窓も同じ）。
    #[test]
    fn llz_rev17_matches_rev16_payloads_and_threads() {
        let data = jittered((1 << 20) + 5000);
        let f16 = encode_blocks(&data, 1, LAYOUT_16).unwrap();
        let f17 = encode_blocks(&data, 1, LAYOUT_17).unwrap();
        assert_eq!(f16.len(), f17.len());
        for (a, b) in f16.iter().zip(&f17) {
            assert_eq!(a.len(), b.len());
            assert_eq!(&a[..8], &b[..8]);
            assert_eq!(u16::from_le_bytes([a[8], a[9]]), FRAME_REV_5);
            assert_eq!(u16::from_le_bytes([b[8], b[9]]), FRAME_REV_6);
            assert_eq!(&a[10..24], &b[10..24]);
            assert_eq!(&a[HEADER..], &b[HEADER..]);
            assert!(validate_frame(a, LAYOUT_17.segment, LAYOUT_17).is_err());
        }
        assert!(validate_frame(&f17[0], data.len(), LAYOUT_17).is_ok());
        assert_eq!(encode_blocks(&data, 4, LAYOUT_17).unwrap(), f17);
        // 復号も同じ（履歴なしの先頭 segment）。
        let out = decode_frame(&f17[0], data.len(), 0, &[], 0, LAYOUT_17).unwrap();
        assert_eq!(out, data);
    }

    /// 窓 128MiB の参照規則（記号列を直接作る。履歴は同じ 4MiB の slice を 32 個並べるので、確保は 4MiB だけ）。
    /// segment 34（wave 開始 136MiB）が距離 100MiB の一致を持つ frame は、revision 17 では復号でき、
    /// revision 16（窓 64MiB）では拒否される。距離が窓と同じ 128MiB（dist0 = 128Mi）は revision 17 でも拒否する。
    #[test]
    fn llz_rev17_reference_window_is_128_mib() {
        let seg = LAYOUT_17.segment;
        let block = 34usize;
        let hist: Vec<u8> = (0..seg).map(|i| (i * 7 % 251) as u8).collect();
        // segment 2..34 の 32 個（履歴の先頭は 136MiB − 128MiB = 8MiB = segment 2）。
        let blocks: Vec<&[u8]> = (0..32).map(|_| &hist[..]).collect();
        let pos = block * seg + 8;
        let syms = |dist0: usize| -> Vec<Sym> {
            let mut s: Vec<Sym> = (0..8).map(|i| Sym::Lit(b'a' + i as u8)).collect();
            s.push(Sym::Match {
                len: 200,
                dist: dist0 as u32,
                near: None,
            });
            s
        };
        let make = |dist0: usize| {
            let body = emit_symbols(&syms(dist0), block * seg, true, true, false);
            let mut want: Vec<u8> = (0..8).map(|i| b'a' + i as u8).collect();
            // 参照元は pos − (dist0 + 1)。履歴の各 segment は同じ内容なので、segment 内の位置だけで決まる。
            let source = (pos - (dist0 + 1)) % seg;
            want.extend_from_slice(&hist[source..source + 200]);
            (frame(METHOD_LZ, &want, &body, FRAME_REV_6), want)
        };
        // 距離 100MiB：revision 17 は復号でき、revision 16（窓 64MiB）は frame revision の取り違えとして拒否する。
        let (f, want) = make((100 << 20) - 1);
        let got = decode_frame_blocks(&f, want.len(), block, &blocks, 2, LAYOUT_17).unwrap();
        assert_eq!(got, want);
        assert!(decode_frame_blocks(&f, want.len(), block, &blocks, 2, LAYOUT_16).is_err());
        // revision 16 の frame として同じ記号列を格納しても、窓 64MiB の外なので拒否する。
        let body = emit_symbols(&syms((100 << 20) - 1), block * seg, true, true, false);
        let f16 = frame(METHOD_LZ, &want, &body, FRAME_REV_5);
        let e = decode_frame_blocks(&f16, want.len(), block, &blocks, 2, LAYOUT_16).unwrap_err();
        assert!(e.contains("outside") && e.contains("window"), "{e}");
        // 窓の端：距離 128MiB（dist0 = 128Mi − 1）は revision 17 で復号でき、dist0 = 128Mi は拒否する。
        let (f, want) = make((128 << 20) - 1);
        assert_eq!(
            decode_frame_blocks(&f, want.len(), block, &blocks, 2, LAYOUT_17).unwrap(),
            want
        );
        let (f, want) = make(128 << 20);
        let e = decode_frame_blocks(&f, want.len(), block, &blocks, 2, LAYOUT_17).unwrap_err();
        assert!(e.contains("outside") && e.contains("window"), "{e}");
    }

    /// revision 17 の作成メモリの配分：置き場は全 entry 長で 384MiB 以上、見積もりは事前検査の 1920MiB 以下、
    /// entry の buffer を足しても 2032MiB 以下。符号化の窓は 256MiB を超える entry だけ 64MiB。
    #[test]
    fn llz_rev17_create_memory_plan_stays_within_budget() {
        const MIB: u64 = 1 << 20;
        let cases: [u64; 9] = [8, 113, 114, 128, 200, 256, 256 + 1, 400, 512];
        for l in cases {
            let len = (l * MIB) as usize;
            let p = pool_budget_for(LAYOUT_17, len);
            assert!(
                (384 * MIB..=640 * MIB).contains(&p),
                "P({l}MiB) = {}",
                p / MIB
            );
            let est = create_estimate_far(LAYOUT_17, len);
            assert!(est <= CREATE_MEMORY_BYTES_FAR, "estimate({l}MiB)");
            assert!(est + l * MIB <= 2032 * MIB, "total({l}MiB)");
            assert_eq!(plan_for(LAYOUT_17, 4, len).pool_budget as u64, p);
        }
        // 設計の例：L ≤ 113MiB で 640、L = 128 で 512、L = 200 で 440、L = 256 で 384、256 を超えると 640（W = 64）。
        for (l, want) in [(8, 640), (113, 640), (128, 512), (200, 440), (256, 384)] {
            assert_eq!(pool_budget_for(LAYOUT_17, (l * MIB) as usize), want * MIB);
        }
        assert_eq!(
            pool_budget_for(LAYOUT_17, (256 * MIB) as usize + 1),
            640 * MIB
        );
        assert_eq!(pool_budget_for(LAYOUT_17, (512 * MIB) as usize), 640 * MIB);
        // 窓：file 長以下（最小 64KiB）で、256MiB を超えると 64MiB。revision 16 の窓は 64MiB のまま。
        assert_eq!(encode_window(LAYOUT_17, 300 << 20), 64 << 20);
        assert_eq!(encode_window(LAYOUT_17, 256 << 20), 128 << 20);
        assert_eq!(encode_window(LAYOUT_17, 100 << 20), 100 << 20);
        assert_eq!(encode_window(LAYOUT_17, 10), 1 << 16);
        assert_eq!(encode_window(LAYOUT_16, 300 << 20), 64 << 20);
        assert_eq!(encode_window(LAYOUT_16, 100 << 20), 64 << 20);
        // revision 16 以前の配分は entry 長によらず変わらない。
        for layout in [LAYOUT_14, LAYOUT_15, LAYOUT_16] {
            assert_eq!(plan_for(layout, 4, 8 << 20).pool_budget, POOL_BUDGET);
            assert_eq!(plan_for(layout, 4, 500 << 20).pool_budget, POOL_BUDGET);
        }
        const { assert!(CREATE_MEMORY_BYTES_FAR > CREATE_MEMORY_BYTES_FINE) };
        const { assert!(CREATE_MEMORY_BYTES_FAR <= 1920 << 20) };
    }

    /// 行頭の空白・数字・語が並ぶログ風の入力（method 4 が縮む）。
    fn line_text(len: usize) -> Vec<u8> {
        let words = [
            "INFO",
            "WARN",
            "block",
            "of",
            "size",
            "from",
            "dfs.DataNode",
            "terminating",
        ];
        let mut x = 0x2468_ace1u32;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        let mut out = Vec::with_capacity(len + 256);
        while out.len() < len {
            let r = next();
            out.extend(std::iter::repeat_n(b' ', (r % 3) as usize * 2));
            let line = format!(
                "{:06} {:06} {} {} {}: blk_{} {} {}\n",
                81_109 + r % 3,
                203_000 + (r >> 4) % 1000,
                100 + (r >> 8) % 400,
                words[(r >> 12) as usize % words.len()],
                words[(r >> 16) as usize % words.len()],
                next() % 1_000_000_000,
                words[(r >> 20) as usize % words.len()],
                next() % 70_000_000,
            );
            out.extend_from_slice(line.as_bytes());
        }
        out.truncate(len);
        out
    }

    /// 置き換えの規則（`choose_line`）：S17 より 0.3% 以上小さいときだけ。境界・同じ長さ・大きいときは置き換えない。
    #[test]
    fn llz_rev18_replacement_rule_needs_three_permille() {
        assert!(choose_line(1000, 997));
        assert!(!choose_line(1000, 998));
        assert!(choose_line(1_000_000, 997_000));
        assert!(!choose_line(1_000_000, 997_001));
        assert!(!choose_line(1000, 1000));
        assert!(!choose_line(1000, 1001));
        assert!(!choose_line(0, 0));
        // S17 が 100 のとき 0.3% は 0.3 byte 未満：1 byte 小さくても置き換える（整数の規則 `(S17 − p4) × 1000 ≥ 3 × S17`）。
        assert!(choose_line(100, 99));
        // 「全 method の最小」ではない：S17 が（混合の条件で）p4 より大きくても、差が 0.3% 未満なら置き換えない。
        assert!(!choose_line(10_000, 9_980));
    }

    /// frame revision 7（archive revision 18）の形式：method 0〜4 を許し、frame revision 7 と archive revision 18 は
    /// 1 対 1。method 4 は revision 17 以前の frame revision では拒否し、method 5 以上は revision 18 でも拒否する。
    #[test]
    fn llz_rev18_format_boundaries() {
        assert_eq!(layout_for(18), Some(LAYOUT_18));
        assert_eq!(layout_for(19), Some(LAYOUT_19));
        assert_eq!(layout_for(20), None);
        let (l17, l18) = (LAYOUT_17, LAYOUT_18);
        assert_eq!(
            (l17.segment, l17.window, l17.near, l17.mix, l17.fine),
            (l18.segment, l18.window, l18.near, l18.mix, l18.fine)
        );
        assert!(l18.line && !l17.line);
        assert_eq!((l17.frame_rev, l18.frame_rev), (FRAME_REV_6, FRAME_REV_7));
        let raw = vec![0u8; 1000];
        let body = [0u8; 100];
        for method in [
            METHOD_STORED,
            METHOD_LZ,
            METHOD_LZ_MIX,
            METHOD_LZ_FINE,
            METHOD_LZ_LINE,
        ] {
            let b: &[u8] = if method == METHOD_STORED { &raw } else { &body };
            let f7 = frame(method, &raw, b, FRAME_REV_7);
            assert!(
                validate_frame(&f7, 1000, LAYOUT_18).is_ok(),
                "method {method}"
            );
            // 18 と 17 の取り違え（frame revision の書き換えを含む）は拒否する。
            assert!(
                validate_frame(&f7, 1000, LAYOUT_17).is_err(),
                "18 frame in 17"
            );
            assert!(validate_frame(&f7, 1000, LAYOUT_16).is_err());
            for rev in [1u16, 2, 3, 4, 5, 6, 8] {
                let f = frame(method, &raw, b, rev);
                assert!(
                    validate_frame(&f, 1000, LAYOUT_18).is_err(),
                    "frame rev {rev} method {method} in 18"
                );
            }
            if method != METHOD_LZ_LINE {
                // method 0〜3 の frame revision 6 は revision 17 が受理する（revision 18 は受理しない）。
                let f6 = frame(method, &raw, b, FRAME_REV_6);
                assert!(validate_frame(&f6, 1000, LAYOUT_17).is_ok());
            }
        }
        // method 4 は frame revision 1〜6（archive revision 12〜17）で拒否する。
        for (rev, layout) in [
            (FRAME_REV_1, LAYOUT_12),
            (FRAME_REV_2, LAYOUT_13),
            (FRAME_REV_3, LAYOUT_14),
            (FRAME_REV_4, LAYOUT_15),
            (FRAME_REV_5, LAYOUT_16),
            (FRAME_REV_6, LAYOUT_17),
        ] {
            let f = frame(METHOD_LZ_LINE, &raw, &body, rev);
            assert!(
                validate_frame(&f, 1000, layout).is_err(),
                "method 4 in rev {rev}"
            );
        }
        // method 5 以上は revision 18 でも拒否する。header の予約（offset 11）と 28..32 が 0 でない frame も拒否する。
        for method in [5u8, 6, 255] {
            let f = frame(method, &raw, &body, FRAME_REV_7);
            assert!(
                validate_frame(&f, 1000, LAYOUT_18).is_err(),
                "method {method}"
            );
        }
        let good = frame(METHOD_LZ_LINE, &raw, &body, FRAME_REV_7);
        for at in [11usize, 28, 29, 30, 31] {
            let mut moved = good.clone();
            moved[at] = 1;
            reseal(&mut moved);
            assert!(
                validate_frame(&moved, 1000, LAYOUT_18).is_err(),
                "offset {at}"
            );
        }
        // payload が 5 byte 未満、または生データ以上の LZ（method 4 を含む）は拒否する（無圧縮にする規則）。
        assert!(
            validate_frame(
                &frame(METHOD_LZ_LINE, &raw, &[0u8; 4], FRAME_REV_7),
                1000,
                LAYOUT_18
            )
            .is_err()
        );
        assert!(
            validate_frame(
                &frame(METHOD_LZ_LINE, &raw, &raw, FRAME_REV_7),
                1000,
                LAYOUT_18
            )
            .is_err()
        );
        // 窓・配分・wave は revision 17 と同じ。
        assert_eq!(wave_start(40, LAYOUT_18), wave_start(40, LAYOUT_17));
        assert_eq!(history_start(40, LAYOUT_18), history_start(40, LAYOUT_17));
        // 書き手は、frame revision や line だけを変えた形式を拒否する。強制の選択は形式を選ぶ。
        for unknown in [
            Layout {
                line: true,
                ..LAYOUT_17
            },
            Layout {
                frame_rev: FRAME_REV_7,
                ..LAYOUT_17
            },
            Layout {
                line: false,
                ..LAYOUT_18
            },
            Layout {
                frame_rev: FRAME_REV_6,
                ..LAYOUT_18
            },
        ] {
            assert!(encode_blocks(&[0u8; 8], 1, unknown).is_err());
        }
        assert!(encode_choice(&[0u8; 8], 1, LAYOUT_18, MixChoice::AllLine).is_ok());
        for layout in [LAYOUT_16, LAYOUT_17] {
            assert!(encode_choice(&[0u8; 8], 1, layout, MixChoice::AllLine).is_err());
        }
    }

    /// revision 18 の frame：thread 数で byte が変わらず、どの frame も revision 17 より大きくならない。method 4 でない
    /// frame は revision 17 と header の frame revision・wire CRC 以外が同じ。強制した method 1〜3 の body は revision 17 と
    /// 同じ。method 4 を強制した frame も往復し、method 4 の frame は S17 より 0.3% 以上小さい。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "9MiB を多数回符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev18_frames_match_rev17_except_method_4_and_round_trip() {
        let data = line_text((9 << 20) + 12_345);
        let f17 = encode_blocks(&data, 1, LAYOUT_17).unwrap();
        let f18 = encode_blocks(&data, 1, LAYOUT_18).unwrap();
        assert_eq!(f17.len(), f18.len());
        let mut chosen = 0;
        for (k, (a, b)) in f17.iter().zip(&f18).enumerate() {
            assert!(b.len() <= a.len(), "frame {k}");
            assert_eq!(u16::from_le_bytes([b[8], b[9]]), FRAME_REV_7);
            if b[10] == METHOD_LZ_LINE {
                chosen += 1;
                assert!(choose_line(
                    a.len() as u64 - HEADER as u64,
                    b.len() as u64 - HEADER as u64
                ));
            } else {
                assert_eq!(a[10..24], b[10..24], "frame {k}");
                assert_eq!(a[HEADER..], b[HEADER..], "frame {k}");
            }
        }
        assert!(chosen > 0, "line-structured text must choose method 4");
        assert!(validate_frame(&f18[0], LAYOUT_18.segment, LAYOUT_18).is_ok());
        for threads in [4usize, 16] {
            assert_eq!(
                encode_blocks(&data, threads, LAYOUT_18).unwrap(),
                f18,
                "t{threads}"
            );
        }
        assert_eq!(decode_all(&f18, data.len(), FRAME_REV_7).unwrap(), data);
        // 強制した method：1〜3 の body は revision 17 と同じ。method 4 は往復する。
        for choice in [MixChoice::AllPlain, MixChoice::AllMix, MixChoice::AllFine] {
            let forced17 = encode_choice(&data, 1, LAYOUT_17, choice).unwrap();
            let forced18 = encode_choice(&data, 1, LAYOUT_18, choice).unwrap();
            assert_eq!(forced17.len(), forced18.len());
            for (a, b) in forced17.iter().zip(&forced18) {
                assert_eq!(a[10..24], b[10..24]);
                assert_eq!(a[HEADER..], b[HEADER..], "{choice:?}");
            }
        }
        let all_line = encode_choice(&data, 1, LAYOUT_18, MixChoice::AllLine).unwrap();
        assert!(
            all_line
                .iter()
                .all(|f| f[10] == METHOD_LZ_LINE || f[10] == METHOD_STORED)
        );
        assert!(all_line.iter().any(|f| f[10] == METHOD_LZ_LINE));
        assert_eq!(
            decode_all(&all_line, data.len(), FRAME_REV_7).unwrap(),
            data
        );
        // method 4 の frame を method 3 などと取り違えた frame は復号で拒否する。
        let at = all_line
            .iter()
            .position(|f| f[10] == METHOD_LZ_LINE)
            .unwrap();
        let ws = wave_start(at, LAYOUT_18);
        let expected = (data.len() - at * LAYOUT_18.segment).min(LAYOUT_18.segment);
        for other in [METHOD_LZ, METHOD_LZ_MIX, METHOD_LZ_FINE] {
            let mut swapped = all_line[at].clone();
            swapped[10] = other;
            reseal(&mut swapped);
            assert!(decode_frame(&swapped, expected, at, &data[..ws], 0, LAYOUT_18).is_err());
        }
    }

    /// revision 18 の `encode_blocks` の frame 列（連結）の CRC32 の基準値（ログ風の入力で method 4 を選ぶ frame を
    /// 含む。thread 1・4・16 で同じ）。revision 12〜17 の基準値（`llz_encode_blocks_crc_is_pinned`）は変えない。
    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "9MiB を多数回符号化するため debug では遅い。release で実行する"
    )]
    fn llz_rev18_crc_is_pinned() {
        let data = line_text((9 << 20) + 12_345);
        let want = 0xbbe3_778d_u32;
        let mut got = Vec::new();
        let mut bad = false;
        for threads in [1usize, 4, 16] {
            let frames = encode_blocks(&data, threads, LAYOUT_18).unwrap();
            assert!(frames.iter().any(|f| f[10] == METHOD_LZ_LINE));
            let crc = crc32(&frames.concat());
            bad |= crc != want;
            got.push(format!("rev18 t{threads} {crc:#010x}"));
        }
        assert!(!bad, "{got:#?}");
    }

    /// method 4 の壊れた payload は panic せずに誤りで拒否する（bit 反転・切り詰め・全 0・全 0xFF）。
    #[test]
    fn llz_rev18_corrupted_line_payloads_do_not_panic() {
        let data = line_text(300_000);
        let frames = encode_choice(&data, 1, LAYOUT_18, MixChoice::AllLine).unwrap();
        assert_eq!(frames[0][10], METHOD_LZ_LINE);
        assert_eq!(
            decode_frame(&frames[0], data.len(), 0, &[], 0, LAYOUT_18).unwrap(),
            data
        );
        let payload = &frames[0][HEADER..];
        let mut rejected = 0;
        let mut x = 0x9e37_79b9u32;
        for _ in 0..200 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let mut bad = payload.to_vec();
            let at = x as usize % bad.len();
            bad[at] ^= 1 << (x >> 29);
            let f = frame(METHOD_LZ_LINE, &data, &bad, FRAME_REV_7);
            if decode_frame(&f, data.len(), 0, &[], 0, LAYOUT_18).is_err() {
                rejected += 1;
            }
        }
        assert!(rejected > 150, "{rejected}");
        for n in [5usize, 6, 100, payload.len() / 2, payload.len() - 1] {
            let f = frame(METHOD_LZ_LINE, &data, &payload[..n], FRAME_REV_7);
            assert!(decode_frame(&f, data.len(), 0, &[], 0, LAYOUT_18).is_err());
        }
        for fill in [0x00u8, 0xFF, 0x55] {
            let mut junk = vec![fill; 4000];
            junk[0] = 0;
            let f = frame(METHOD_LZ_LINE, &data, &junk, FRAME_REV_7);
            assert!(decode_frame(&f, data.len(), 0, &[], 0, LAYOUT_18).is_err());
        }
    }

    /// revision 18 の作成メモリの配分は revision 17 と同じ：置き場は全 entry 長で 384MiB 以上、見積もりは事前検査の
    /// 1920MiB 以下、entry の buffer を足しても 2032MiB 以下。窓と置き場の絞り方（256MiB 超で窓 64MiB）も同じ値になる。
    #[test]
    fn llz_rev18_create_memory_plan_stays_within_budget() {
        const MIB: u64 = 1 << 20;
        for l in [
            8u64,
            9,
            64,
            111,
            112,
            113,
            114,
            128,
            200,
            256,
            256 + 1,
            400,
            512,
        ] {
            let len = (l * MIB) as usize;
            let p = pool_budget_for(LAYOUT_18, len);
            assert!(
                (384 * MIB..=640 * MIB).contains(&p),
                "P({l}MiB) = {}",
                p / MIB
            );
            let est = create_estimate_far(LAYOUT_18, len);
            assert!(est <= CREATE_MEMORY_BYTES_LINE, "estimate({l}MiB)");
            assert!(est + l * MIB <= 2032 * MIB, "total({l}MiB)");
            assert_eq!(plan_for(LAYOUT_18, 4, len).pool_budget as u64, p);
            assert_eq!(encode_window(LAYOUT_18, len), encode_window(LAYOUT_17, len));
            assert_eq!(p, pool_budget_for(LAYOUT_17, len), "P18 == P17 ({l}MiB)");
        }
        for (l, want) in [(8, 640), (111, 640), (128, 512), (200, 440), (256, 384)] {
            assert_eq!(
                pool_budget_for(LAYOUT_18, (l * MIB) as usize),
                want * MIB,
                "{l}"
            );
        }
        assert_eq!(
            pool_budget_for(LAYOUT_18, (256 * MIB) as usize + 1),
            640 * MIB
        );
        assert_eq!(pool_budget_for(LAYOUT_18, (512 * MIB) as usize), 640 * MIB);
        const { assert!(CREATE_MEMORY_BYTES_LINE == CREATE_MEMORY_BYTES_FAR) };
        const { assert!(CREATE_MEMORY_BYTES_LINE <= 2032 << 20) };
    }

    fn noise(len: usize, mut seed: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 24) as u8
            })
            .collect()
    }

    fn mixed_with_noise() -> Vec<u8> {
        let mut data = line_text((9 << 20) + 12_345);
        let blob = noise(700_001, 0x1234_5678_9abc_def1);
        data[1_000_003..1_000_003 + blob.len()].copy_from_slice(&blob);
        data[4_194_304..4_194_304 + blob.len()].copy_from_slice(&noise(blob.len(), 77));
        data[8_500_000..8_500_000 + blob.len()].copy_from_slice(&blob);
        let tail = data.len() - 300_000;
        data[tail..].copy_from_slice(&noise(300_000, 99));
        data
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "slow without optimizations")]
    fn llz_rev19_raw_chunks_round_trip() {
        let data = mixed_with_noise();
        let frames = encode_blocks(&data, 1, LAYOUT_19).unwrap();
        assert!(frames.iter().any(|f| f[11] == 1));
        for threads in [4usize, 16] {
            assert!(encode_blocks(&data, threads, LAYOUT_19).unwrap() == frames);
        }
        assert!(decode_all(&frames, data.len(), FRAME_REV_8).unwrap() == data);
        for choice in [
            MixChoice::AllPlain,
            MixChoice::AllMix,
            MixChoice::AllFine,
            MixChoice::AllLine,
        ] {
            let frames = encode_choice(&data, 4, LAYOUT_19, choice).unwrap();
            assert!(frames.iter().any(|f| f[11] != 0));
            assert!(decode_all(&frames, data.len(), FRAME_REV_8).unwrap() == data);
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "slow without optimizations")]
    fn llz_rev19_without_raw_chunks_matches_rev18() {
        let data = line_text((9 << 20) + 12_345);
        let f18 = encode_blocks(&data, 4, LAYOUT_18).unwrap();
        let f19 = encode_blocks(&data, 4, LAYOUT_19).unwrap();
        assert_eq!(f18.len(), f19.len());
        for (a, b) in f18.iter().zip(&f19) {
            assert_eq!(a[10..24], b[10..24]);
            assert!(a[HEADER..] == b[HEADER..]);
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "slow without optimizations")]
    fn llz_rev19_rejects_malformed_raw_chunks() {
        let data = mixed_with_noise();
        let frames = encode_blocks(&data, 4, LAYOUT_19).unwrap();
        let size = LAYOUT_19.segment;
        let good = frames[0].clone();
        assert_eq!(good[11], 1);
        let rejected = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut f = good.clone();
            edit(&mut f);
            let len = (f.len() - HEADER) as u32;
            f[16..20].copy_from_slice(&len.to_le_bytes());
            reseal(&mut f);
            assert!(validate_frame(&f, size, LAYOUT_19).is_err());
        };
        let table = HEADER..HEADER + codec::RAW_TABLE_BYTES;
        for flag in [2u8, 255] {
            rejected(&|f| f[11] = flag);
        }
        rejected(&|f| f[10] = METHOD_STORED);
        rejected(&|f| f[table.clone()].fill(0));
        rejected(&|f| f[table.clone()].fill(0xFF));
        rejected(&|f| f.truncate(table.end - 1));
        let count = codec::RawTable(good[table.clone()].try_into().unwrap()).count();
        rejected(&|f| f.truncate(table.end + count * codec::RAW_CHUNK + 4));
        let mut as18 = good.clone();
        as18[8] = FRAME_REV_7 as u8;
        reseal(&mut as18);
        assert!(validate_frame(&as18, size, LAYOUT_18).is_err());
        let last = frames.len() - 1;
        let expected = data.len() - last * size;
        assert_ne!(expected % codec::RAW_CHUNK, 0);
        assert_eq!(frames[last][11], 1);
        for beyond in [expected / codec::RAW_CHUNK, codec::RAW_TABLE_BYTES * 8 - 1] {
            let mut f = frames[last].clone();
            f[HEADER + beyond / 8] |= 1 << (beyond % 8);
            reseal(&mut f);
            assert!(validate_frame(&f, expected, LAYOUT_19).is_err());
        }
        for at in (HEADER..good.len()).step_by(good.len() / 97) {
            let mut f = good.clone();
            f[at] ^= 0x55;
            reseal(&mut f);
            assert!(decode_frame(&f, size, 0, &[], 0, LAYOUT_19).is_err());
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "slow without optimizations")]
    fn llz_rev19_all_noise_is_stored() {
        let data = noise(9 << 20, 5);
        let frames = encode_blocks(&data, 4, LAYOUT_19).unwrap();
        assert!(frames.iter().all(|f| f[10] == METHOD_STORED && f[11] == 0));
        assert!(decode_all(&frames, data.len(), FRAME_REV_8).unwrap() == data);
    }

    #[test]
    fn llz_rev19_format_boundaries() {
        assert_eq!(
            LAYOUT_19,
            Layout {
                frame_rev: 8,
                raw: true,
                ..LAYOUT_18
            }
        );
        assert_eq!(
            codec::RAW_TABLE_BYTES * 8 * codec::RAW_CHUNK,
            LAYOUT_19.segment
        );
        let raw = noise(1000, 3);
        let stored = frame(METHOD_STORED, &raw, &raw, FRAME_REV_8);
        assert!(validate_frame(&stored, 1000, LAYOUT_19).is_ok());
        for layout in [LAYOUT_16, LAYOUT_17, LAYOUT_18] {
            assert!(validate_frame(&stored, 1000, layout).is_err());
        }
        let flagged = frame_with_flag(METHOD_LZ, 1, &raw, &[0u8; 64], FRAME_REV_8);
        assert!(validate_frame(&flagged, 1000, LAYOUT_19).is_err());
    }

    fn encode_raw_pattern(data: &[u8]) -> Vec<u8> {
        let frames = encode_blocks(data, 1, LAYOUT_19).unwrap();
        assert_eq!(frames.len(), 1);
        let got = decode_frame(&frames[0], data.len(), 0, &[], 0, LAYOUT_19).unwrap();
        assert!(got == data);
        frames[0].clone()
    }

    #[test]
    fn llz_rev19_raw_chunks_at_every_edge() {
        const K: usize = codec::RAW_CHUNK;
        let text = line_text(8 * K);
        for (pattern, tail) in [
            (&[true, false][..], 0),
            (&[false, true], 0),
            (&[false, true], 1),
            (&[true, false, true, true, false], 777),
            (&[true, true], 5000),
            (&[false, true, false], K - 1),
        ] {
            let mut data = Vec::new();
            for (i, &is_noise) in pattern.iter().enumerate() {
                if is_noise {
                    data.extend(noise(K, 1000 + i as u64));
                } else {
                    data.extend_from_slice(&text[i * K..(i + 1) * K]);
                }
            }
            data.extend_from_slice(&text[..tail]);
            let f = encode_raw_pattern(&data);
            assert_eq!(f[11], 1, "{pattern:?} {tail}");
            for (i, &is_noise) in pattern.iter().enumerate() {
                assert_eq!(f[HEADER + i / 8] >> (i % 8) & 1 == 1, is_noise, "{i}");
            }
        }
    }

    #[test]
    fn llz_rev19_matches_read_raw_chunks() {
        const K: usize = codec::RAW_CHUNK;
        let blob = noise(K, 42);
        let mut data = blob.clone();
        data.extend(std::iter::repeat_n(b'a', K));
        data.extend(noise(K, 43));
        data.extend(std::iter::repeat_n(b'a', K));
        data.extend_from_slice(&blob);
        let f = encode_raw_pattern(&data);
        assert_eq!(f[11], 1);
        assert_eq!(f[HEADER], 0b0000_0101);
        assert!(f.len() < HEADER + 32 + 2 * K + 2000);
    }

    #[test]
    fn llz_rev19_rejects_a_match_across_a_run_end() {
        const K: usize = codec::RAW_CHUNK;
        let data = vec![b'a'; 5 * K];
        let whole = encode_blocks(&data, 1, LAYOUT_18).unwrap();
        let mut table = codec::RawTable::EMPTY;
        table.insert(4);
        let mut payload = raw_prefix(&table, &data);
        payload.extend_from_slice(&whole[0][HEADER..]);
        let f = frame_with_flag(whole[0][10], 1, &data, &payload, FRAME_REV_8);
        assert!(validate_frame(&f, data.len(), LAYOUT_19).is_ok());
        let error = decode_frame(&f, data.len(), 0, &[], 0, LAYOUT_19).unwrap_err();
        assert!(error.contains("match beyond block size"), "{error}");
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "slow without optimizations")]
    fn llz_rev19_crc_is_pinned() {
        let data = mixed_with_noise();
        for threads in [1usize, 4, 16] {
            let joined = encode_blocks(&data, threads, LAYOUT_19).unwrap().concat();
            assert_eq!(crc32(&joined), 0x68e2_e5f1, "t{threads}");
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "slow without optimizations")]
    fn llz_rev19_early_parses_do_not_change_raw_chunks() {
        let mut data = line_text((1 << 20) + 4321);
        data[100_000..300_000].copy_from_slice(&noise(200_000, 11));
        data[700_000..900_000].copy_from_slice(&noise(200_000, 12));
        let settings = codec::Settings {
            window: 1 << 20,
            cut: CUT,
            nice: NICE,
            segment: 128 << 10,
            wave: WAVE,
            near: true,
            wide: true,
            coding: codec::Coding::Quad,
            raw: true,
        };
        let encode = |budget: usize, threads: usize| {
            let plan = par::Plan {
                find_unit: 16 << 10,
                batch: 4,
                pool_budget: budget,
                chunk_matches: 1024,
            };
            let mut bodies = Vec::new();
            let stats = par::encode_bodies(&data, &settings, &plan, threads, &mut |_, out| {
                bodies.push((out.raw, out.plain, out.mix, out.fine, out.line));
                Ok(())
            })?;
            Ok::<_, String>((bodies, stats.early_parses))
        };
        let (reference, none) = encode(usize::MAX, 4).unwrap();
        assert_eq!(none, 0);
        assert!(reference.iter().any(|b| !b.0.is_empty()));
        let mut early = 0;
        for threads in [1usize, 4] {
            let growth = (16 << 10) * par::MAX_PAIRS * par::STORED_MATCH_BYTES
                + threads * 1024 * par::STORED_MATCH_BYTES;
            for step in 1..=12 {
                match encode(growth + step * (192 << 10), threads) {
                    Ok((got, count)) => {
                        assert!(got == reference, "step {step} threads {threads}");
                        early += count;
                    }
                    Err(e) => assert!(e.contains("memory budget"), "{e}"),
                }
            }
        }
        assert!(early > 0);
    }
}
