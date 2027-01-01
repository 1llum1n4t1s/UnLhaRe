//! revision 12・13・14・15・16・17・18（大きな entry を長距離LZ LLZ1BLK で格納。13 は近傍距離符号を加えた frame revision 2、
//! 14 は同じ符号で segment を 4MiB に広げた frame revision 3、15 はさらに literal の混合と slot 文脈の
//! 長さ 8 区分を加えた frame revision 4、16 は literal の 16bit 確率（method 3）を加えた frame revision 5、
//! 17 は revision 16 と同じ符号で窓を 128MiB に広げた frame revision 6、18 は行の中の位置の文脈つきの
//! method 4 を加えた frame revision 7）の公開API往復と拒否。
//! - 8MiB 以上の entry は LLZ1BLK、小さな entry は revision 11 と同じ候補を使う。
//! - 作成の worker 数で書庫の byte は変わらない。codec memory が足りなければ処理前に拒否する。
//! - 逐次・並列（wave 単位）の展開と検証で元に戻る。
//! - revision 11 へ書き換えた書庫、payload を壊した書庫は拒否し、entry を公開しない。
//!
//! 9MiB の入力を符号化するため、debug build では時間がかかる。release で実行する
//! （`cargo test --release --test lhc_long_e2e`）。
use crc_fast::{CrcAlgorithm, Digest, checksum};
use std::{fs, path::PathBuf};
use unlhare::{
    Error, ExtractOptions, Limits, SourceEntry,
    lhc::{self, BlockStrategy, CreateOptions},
};
#[path = "common/lhc_e2e_root.rs"]
mod lhc_e2e_root;

const LLZ_MAGIC: &[u8; 8] = b"LLZ1BLK\0";

fn root(tag: &str) -> PathBuf {
    let root = lhc_e2e_root::path(&format!("long-{tag}"));
    fs::create_dir_all(&root).unwrap();
    root
}
fn u32_at(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
}
// LLZ1BLK の wire CRC（header の 0..24 と 28..32、payload）を付け直す。
fn seal(frame: &mut [u8]) {
    let mut crc = Digest::new(CrcAlgorithm::Crc32IsoHdlc);
    crc.update(&frame[..24]);
    crc.update(&frame[28..]);
    frame[24..28].copy_from_slice(&(crc.finalize() as u32).to_le_bytes());
}
fn with_revision(archive: &[u8], revision: u8) -> Vec<u8> {
    let mut bytes = archive.to_vec();
    bytes[8] = revision;
    let crc = checksum(CrcAlgorithm::Crc32IsoHdlc, &bytes[..28]) as u32;
    bytes[28..32].copy_from_slice(&crc.to_le_bytes());
    bytes
}

// 語の並びに、数MiB前の断片の写しを混ぜたテキスト。長距離の一致が効く入力。
fn text(len: usize, seed: u32) -> Vec<u8> {
    let words = [
        "the ",
        "archive ",
        "keeps ",
        "every ",
        "block ",
        "and ",
        "checks ",
        "its ",
        "crc ",
        "<page>",
        "</page>\n",
        "long ",
        "range ",
        "match ",
    ];
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        if state.is_multiple_of(89) && out.len() > 3 << 20 {
            let from = out.len() - (2 << 20) - (state as usize % (1 << 20));
            let piece = out[from..from + 300].to_vec();
            out.extend_from_slice(&piece);
        } else {
            out.extend_from_slice(words[(state % words.len() as u32) as usize].as_bytes());
        }
    }
    out.truncate(len);
    out
}

/// 次の byte が直前の byte と 6bit の乱数で決まる、literal ばかりの入力（直前 1 byte 全体の文脈を使う混合で縮む）。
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

/// 文の写しの中に、ときどき文脈に沿った literal が混じる入力（literal は生データの 1/8 以下で、混合で縮む）。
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

/// 13MiB（4MiB の segment が 3 つと 1MiB）：wave 0 は literal が少なく混合で縮む 8MiB（密度は上限以下）、wave 1 は
/// wave 0 の写し（長い一致ばかりで、混合しても縮みはしきい値に届かない）。revision 15・16 とも method が 2、2、1、1 になる。
fn two_kinds() -> Vec<u8> {
    let mut data = sparse_literals(8 << 20, 0x1357_9bdf);
    let copy_a = data[..4 << 20].to_vec();
    let copy_b = data[4 << 20..5 << 20].to_vec();
    data.extend_from_slice(&copy_a);
    data.extend_from_slice(&copy_b);
    data
}

fn create(
    root: &std::path::Path,
    name: &str,
    threads: usize,
    memory: u64,
) -> unlhare::Result<PathBuf> {
    create_with(root, name, threads, memory, BlockStrategy::LongRangeTrial)
}
fn create_with(
    root: &std::path::Path,
    name: &str,
    threads: usize,
    memory: u64,
    strategy: BlockStrategy,
) -> unlhare::Result<PathBuf> {
    let archive = root.join(name);
    lhc::create_archive(
        &archive,
        &[
            SourceEntry {
                path: root.join("big.txt"),
                name: "big.txt".into(),
            },
            SourceEntry {
                path: root.join("small.txt"),
                name: "small.txt".into(),
            },
        ],
        &CreateOptions {
            block_strategy: strategy,
            max_codec_memory_bytes: memory,
            threads,
            skip_fsync: true,
            ..Default::default()
        },
    )?;
    Ok(archive)
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "9MiB の符号化に時間がかかるため release で実行する"
)]
fn revision12_long_entries_round_trip_and_reject_corruption() {
    let root = root("archive");
    let big = text((9 << 20) + 4321, 0x9e37_79b9);
    let small = text(300_000, 0x1234_5678);
    fs::write(root.join("big.txt"), &big).unwrap();
    fs::write(root.join("small.txt"), &small).unwrap();
    let memory = lhc::LONG_RANGE_CREATE_MEMORY_BYTES;

    // codec memory が足りなければ処理前に拒否し、書庫を作らない。
    let refused = create(&root, "refused.lhc", 1, lhc::CODEC_MEMORY_BYTES);
    assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
    assert!(!root.join("refused.lhc").exists());

    let archive = create(&root, "long.lhc", 1, memory).unwrap();
    let parallel = create(&root, "long-4.lhc", 4, memory).unwrap();
    let base = fs::read(&archive).unwrap();
    assert_eq!(
        base,
        fs::read(&parallel).unwrap(),
        "worker count must not change bytes"
    );
    assert_eq!(base[8], 12, "archive revision");
    let prefix = 32 + u32_at(&base, 20);
    let first = u32_at(&base, prefix);
    assert_eq!(
        &base[prefix + 4..prefix + 12],
        LLZ_MAGIC,
        "big entry uses LLZ1BLK"
    );
    // 小さな entry の frame は LLZ1BLK ではない（big の frame 列と CRC の後ろ）。
    let mut at = prefix;
    let mut remaining = big.len();
    while remaining != 0 {
        at += 4 + u32_at(&base, at);
        remaining -= remaining.min(1 << 20);
    }
    at += 4;
    assert_ne!(
        &base[at + 4..at + 12],
        LLZ_MAGIC,
        "small entry stays revision 11"
    );

    let limits = Limits::default();
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&archive, &limits, &options)
                .unwrap()
                .bytes,
            (big.len() + small.len()) as u64
        );
        let output = root.join(format!("out-{threads}"));
        lhc::extract_archive_with_options(&archive, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), big);
        assert_eq!(fs::read(output.join("small.txt")).unwrap(), small);
    }
    let listed = lhc::list_archive(&archive, &limits).unwrap();
    assert_eq!(listed.len(), 2);

    // LLZ1BLK は revision 11 の family 境界の外。
    let downgraded = root.join("revision-11.lhc");
    fs::write(&downgraded, with_revision(&base, 11)).unwrap();
    assert!(lhc::verify_archive(&downgraded, &limits).is_err());

    // 2 つ目の wave の block（block 2）の payload を壊す（wire CRC の付け直しあり・なし）。
    let mut block2 = prefix + 4 + first;
    block2 += 4 + u32_at(&base, block2);
    let length2 = u32_at(&base, block2);
    assert_eq!(&base[block2 + 4..block2 + 12], LLZ_MAGIC);
    for (index, reseal) in [(0usize, false), (1, true)] {
        let mut broken = base.clone();
        broken[block2 + 4 + 32 + length2 / 2] ^= 0x24;
        if reseal {
            seal(&mut broken[block2 + 4..block2 + 4 + length2]);
        }
        let path = root.join(format!("broken-{index}.lhc"));
        fs::write(&path, &broken).unwrap();
        for threads in [0, 1, 4] {
            let options = ExtractOptions {
                threads,
                ..Default::default()
            };
            assert!(lhc::verify_archive_with_options(&path, &limits, &options).is_err());
            let output = root.join(format!("broken-out-{index}-{threads}"));
            assert!(lhc::extract_archive_with_options(&path, &output, &limits, &options).is_err());
            assert!(!output.join("big.txt").exists());
        }
    }

    // LLZ1BLK は単独の block としては復号しない。
    let frame = &base[prefix + 4..prefix + 4 + first];
    assert!(lhc::decompress_block(frame).is_err());
}

/// big.txt の全 frame の位置（長さ prefix の位置）。manifest の直後から big.txt の block が並ぶ。
fn big_frames(archive: &[u8], len: usize) -> Vec<usize> {
    let mut at = 32 + u32_at(archive, 20);
    let mut out = Vec::new();
    let mut remaining = len;
    while remaining != 0 {
        out.push(at);
        at += 4 + u32_at(archive, at);
        remaining -= remaining.min(1 << 20);
    }
    out
}
fn frame_rev(archive: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(archive[at + 4 + 8..at + 4 + 10].try_into().unwrap())
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "9MiB の符号化に時間がかかるため release で実行する"
)]
fn revision13_near_entries_round_trip_and_reject_cross_revision() {
    let root = root("near");
    let big = text((9 << 20) + 4321, 0x9e37_79b9);
    let small = text(300_000, 0x1234_5678);
    fs::write(root.join("big.txt"), &big).unwrap();
    fs::write(root.join("small.txt"), &small).unwrap();
    let memory = lhc::LONG_RANGE_CREATE_MEMORY_BYTES;
    let near = BlockStrategy::LongRangeNearTrial;

    // codec memory の条件は revision 12 と同じ。足りなければ処理前に拒否し、書庫を作らない。
    let refused = create_with(&root, "refused.lhc", 1, lhc::CODEC_MEMORY_BYTES, near);
    assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
    assert!(!root.join("refused.lhc").exists());

    let one = create_with(&root, "near-1.lhc", 1, memory, near).unwrap();
    let four = create_with(&root, "near-4.lhc", 4, memory, near).unwrap();
    let v13 = fs::read(&one).unwrap();
    assert_eq!(
        v13,
        fs::read(&four).unwrap(),
        "worker count must not change bytes"
    );
    assert_eq!(v13[8], 13, "archive revision");
    let v12_path = create(&root, "plain.lhc", 4, memory).unwrap();
    let v12 = fs::read(&v12_path).unwrap();
    assert_eq!(v12[8], 12, "revision 12 archive");

    // frame revision は archive revision と 1 対 1（13 は 2、12 は 1）。
    let frames13 = big_frames(&v13, big.len());
    let frames12 = big_frames(&v12, big.len());
    assert_eq!(frames13.len(), frames12.len());
    for (&a, &b) in frames13.iter().zip(&frames12) {
        assert_eq!(&v13[a + 4..a + 12], LLZ_MAGIC);
        assert_eq!(&v12[b + 4..b + 12], LLZ_MAGIC);
        assert_eq!(frame_rev(&v13, a), 2);
        assert_eq!(frame_rev(&v12, b), 1);
    }
    // 小さな entry は従来どおり LLZ1BLK ではない（big の最後の frame と CRC の後ろ）。
    let last = *frames13.last().unwrap();
    let after_big = last + 4 + u32_at(&v13, last) + 4;
    assert_ne!(&v13[after_big + 4..after_big + 12], LLZ_MAGIC);

    // 一覧・検証・展開（逐次・並列）で元に戻り、revision 12 の書庫も引き続き読める。
    let limits = Limits::default();
    for (label, archive) in [("13", &one), ("12", &v12_path)] {
        assert_eq!(lhc::list_archive(archive, &limits).unwrap().len(), 2);
        for threads in [0, 1, 4] {
            let options = ExtractOptions {
                threads,
                skip_fsync: true,
                ..Default::default()
            };
            assert_eq!(
                lhc::verify_archive_with_options(archive, &limits, &options)
                    .unwrap()
                    .bytes,
                (big.len() + small.len()) as u64
            );
            let output = root.join(format!("out-{label}-{threads}"));
            lhc::extract_archive_with_options(archive, &output, &limits, &options).unwrap();
            assert_eq!(fs::read(output.join("big.txt")).unwrap(), big);
            assert_eq!(fs::read(output.join("small.txt")).unwrap(), small);
        }
    }

    // 版の境界：書庫の revision を書き換える（header CRC は付け直す）と、frame revision と合わず拒否する。
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("rev 2 frames in a rev 12 archive", with_revision(&v13, 12)),
        ("rev 1 frames in a rev 13 archive", with_revision(&v12, 13)),
        ("rev 13 archive read as 11", with_revision(&v13, 11)),
        ("rev 13 archive read as 14", with_revision(&v13, 14)),
        ("rev 13 archive read as 15", with_revision(&v13, 15)),
    ];
    // frame revision だけを書き換える（wire CRC は付け直す）。archive の revision とは合わない。
    for (label, source, frames, from, to) in [
        (
            "rev 2 frame rewritten as rev 1 in a rev 13 archive",
            &v13,
            &frames13,
            2u16,
            1u16,
        ),
        (
            "rev 1 frame rewritten as rev 2 in a rev 12 archive",
            &v12,
            &frames12,
            1,
            2,
        ),
        (
            "rev 2 frame rewritten as rev 3 in a rev 13 archive",
            &v13,
            &frames13,
            2,
            3,
        ),
    ] {
        let mut bytes = source.clone();
        let at = frames[1];
        let length = u32_at(&bytes, at);
        assert_eq!(frame_rev(&bytes, at), from);
        bytes[at + 4 + 8..at + 4 + 10].copy_from_slice(&to.to_le_bytes());
        seal(&mut bytes[at + 4..at + 4 + length]);
        cases.push((label, bytes));
    }
    for (index, (label, bytes)) in cases.iter().enumerate() {
        let path = root.join(format!("cross-{index}.lhc"));
        fs::write(&path, bytes).unwrap();
        for threads in [0, 1, 4] {
            let options = ExtractOptions {
                threads,
                ..Default::default()
            };
            assert!(
                lhc::verify_archive_with_options(&path, &limits, &options).is_err(),
                "{label} must be rejected (threads {threads})"
            );
            let output = root.join(format!("cross-out-{index}-{threads}"));
            assert!(
                lhc::extract_archive_with_options(&path, &output, &limits, &options).is_err(),
                "{label} extraction must fail (threads {threads})"
            );
            assert!(!output.join("big.txt").exists());
        }
    }

    // payload の破損（wire CRC の付け直しあり・なし）は revision 13 でも拒否し、公開しない。
    let block2 = frames13[2];
    let length2 = u32_at(&v13, block2);
    for (index, reseal) in [(0usize, false), (1, true)] {
        let mut broken = v13.clone();
        broken[block2 + 4 + 32 + length2 / 2] ^= 0x24;
        if reseal {
            seal(&mut broken[block2 + 4..block2 + 4 + length2]);
        }
        let path = root.join(format!("broken-13-{index}.lhc"));
        fs::write(&path, &broken).unwrap();
        for threads in [0, 1, 4] {
            let options = ExtractOptions {
                threads,
                ..Default::default()
            };
            assert!(lhc::verify_archive_with_options(&path, &limits, &options).is_err());
            let output = root.join(format!("broken-13-out-{index}-{threads}"));
            assert!(lhc::extract_archive_with_options(&path, &output, &limits, &options).is_err());
            assert!(!output.join("big.txt").exists());
        }
    }
}

// ---- revision 14（segment 4MiB、frame revision 3） ----

const MIB: usize = 1 << 20;

/// 長さ prefix の位置から、`len` byte の entry の frame の位置を `unit` 単位で数えて並べる。
fn frames_at(archive: &[u8], start: usize, len: usize, unit: usize) -> Vec<usize> {
    let mut at = start;
    let mut out = Vec::new();
    let mut remaining = len;
    while remaining != 0 {
        out.push(at);
        at += 4 + u32_at(archive, at);
        remaining -= remaining.min(unit);
    }
    out
}
/// 位置 `at` の frame（長さ prefix 付き）を `frame` に置き換える。
fn replace_frame(archive: &[u8], at: usize, frame: &[u8]) -> Vec<u8> {
    let old = u32_at(archive, at);
    let mut out = archive[..at].to_vec();
    out.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    out.extend_from_slice(frame);
    out.extend_from_slice(&archive[at + 4 + old..]);
    out
}
/// 位置 `at` の長さ prefix だけを書き換える（後ろの byte は動かさない）。
fn set_prefix(archive: &[u8], at: usize, length: u32) -> Vec<u8> {
    let mut out = archive.to_vec();
    out[at..at + 4].copy_from_slice(&length.to_le_bytes());
    out
}
/// LLZ1BLK の frame の生データ長（header の 12..16）を書き換え、wire CRC を付け直す。
fn with_raw_length(frame: &[u8], raw: u32) -> Vec<u8> {
    let mut out = frame.to_vec();
    out[12..16].copy_from_slice(&raw.to_le_bytes());
    seal(&mut out);
    out
}

/// 逐次・並列の検証と展開が失敗し、big.txt を公開しないことを確かめる。
fn assert_rejected(root: &std::path::Path, label: &str, bytes: &[u8], must_contain: Option<&str>) {
    assert_rejected_entry(root, label, bytes, must_contain, "big.txt");
}

/// 壊した entry（`broken`）が公開されないことまで確かめる（それより前の entry は公開されうる）。
fn assert_rejected_entry(
    root: &std::path::Path,
    label: &str,
    bytes: &[u8],
    must_contain: Option<&str>,
    broken: &str,
) {
    let limits = Limits::default();
    let path = root.join(format!("bad-{}.lhc", label.replace([' ', '/'], "_")));
    fs::write(&path, bytes).unwrap();
    // 一覧は frame の構造（長さ・family・LLZ1BLK の規則）だけを検査する。
    if let Some(text) = must_contain {
        let error = lhc::list_archive(&path, &limits).expect_err(label);
        assert!(error.to_string().contains(text), "{label}: {error}");
    }
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert!(
            lhc::verify_archive_with_options(&path, &limits, &options).is_err(),
            "{label} must be rejected (threads {threads})"
        );
        let output = root.join(format!(
            "bad-out-{}-{threads}",
            label.replace([' ', '/'], "_")
        ));
        assert!(
            lhc::extract_archive_with_options(&path, &output, &limits, &options).is_err(),
            "{label} extraction must fail (threads {threads})"
        );
        assert!(!output.join(broken).exists(), "{label}: entry published");
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "9MiB の符号化に時間がかかるため release で実行する"
)]
fn revision14_wide_entries_round_trip_and_reject_malformed_frames() {
    let root = root("wide");
    let big = text((9 << 20) + 4321, 0x9e37_79b9);
    let small = text(300_000, 0x1234_5678);
    let exact = text(8 << 20, 0x0bad_cafe);
    fs::write(root.join("big.txt"), &big).unwrap();
    fs::write(root.join("small.txt"), &small).unwrap();
    fs::write(root.join("exact.txt"), &exact).unwrap();
    let wide = BlockStrategy::LongRangeWideTrial;
    let sources = || {
        ["big.txt", "small.txt", "exact.txt"].map(|name| SourceEntry {
            path: root.join(name),
            name: name.into(),
        })
    };
    let make = |name: &str, threads: usize, memory: u64, strategy: BlockStrategy| {
        let archive = root.join(name);
        lhc::create_archive(
            &archive,
            &sources(),
            &CreateOptions {
                block_strategy: strategy,
                max_codec_memory_bytes: memory,
                threads,
                skip_fsync: true,
                ..Default::default()
            },
        )
        .map(|()| archive)
    };
    let memory = lhc::LONG_RANGE_WIDE_CREATE_MEMORY_BYTES;
    assert!(memory > lhc::LONG_RANGE_CREATE_MEMORY_BYTES);

    // codec memory が足りなければ処理前に拒否し、書庫を作らない（revision 12・13 の予算でも足りない）。
    for short in [lhc::CODEC_MEMORY_BYTES, lhc::LONG_RANGE_CREATE_MEMORY_BYTES] {
        let refused = make("refused.lhc", 1, short, wide);
        assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
        assert!(!root.join("refused.lhc").exists());
    }

    let one = make("wide-1.lhc", 1, memory, wide).unwrap();
    let four = make("wide-4.lhc", 4, memory, wide).unwrap();
    let zero = make("wide-0.lhc", 0, memory, wide).unwrap();
    let v14 = fs::read(&one).unwrap();
    for other in [&zero, &four] {
        assert_eq!(
            v14,
            fs::read(other).unwrap(),
            "worker count must not change bytes"
        );
    }
    assert_eq!(v14[8], 14, "archive revision");

    // big は 4MiB 単位の LLZ1BLK（最後だけ端数）、small は LLZ1BLK ではない、exact は 4MiB の 2 frame。
    let start = 32 + u32_at(&v14, 20);
    let big_frames = frames_at(&v14, start, big.len(), 4 * MIB);
    assert_eq!(big_frames.len(), 3);
    for &at in &big_frames {
        assert_eq!(&v14[at + 4..at + 12], LLZ_MAGIC);
        assert_eq!(frame_rev(&v14, at), 3);
    }
    assert_eq!(u32_at(&v14, big_frames[0] + 4 + 12), 4 * MIB, "raw length");
    assert_eq!(u32_at(&v14, big_frames[2] + 4 + 12), MIB + 4321, "tail");
    let last = *big_frames.last().unwrap();
    let small_at = last + 4 + u32_at(&v14, last) + 4;
    assert_ne!(&v14[small_at + 4..small_at + 12], LLZ_MAGIC);
    let small_frames = frames_at(&v14, small_at, small.len(), MIB);
    let last = *small_frames.last().unwrap();
    let exact_at = last + 4 + u32_at(&v14, last) + 4;
    let exact_frames = frames_at(&v14, exact_at, exact.len(), 4 * MIB);
    assert_eq!(exact_frames.len(), 2);
    for &at in &exact_frames {
        assert_eq!(&v14[at + 4..at + 12], LLZ_MAGIC);
        assert_eq!(u32_at(&v14, at + 4 + 12), 4 * MIB);
    }

    // 一覧・検証・展開（threads 0/1/4）で元に戻る。
    let limits = Limits::default();
    let total = (big.len() + small.len() + exact.len()) as u64;
    assert_eq!(lhc::list_archive(&one, &limits).unwrap().len(), 3);
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&one, &limits, &options)
                .unwrap()
                .bytes,
            total
        );
        let output = root.join(format!("out-14-{threads}"));
        lhc::extract_archive_with_options(&one, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), big);
        assert_eq!(fs::read(output.join("small.txt")).unwrap(), small);
        assert_eq!(fs::read(output.join("exact.txt")).unwrap(), exact);
    }

    // revision 11 で作った書庫（8MiB 以上の entry も 1MiB の block）は、revision 14 としても正しい書庫。
    // 他 family の entry は単位 1MiB で、LLZ1BLK を置けない。
    let plain11 = fs::read(
        make(
            "plain-11.lhc",
            1,
            lhc::CODEC_MEMORY_BYTES,
            BlockStrategy::PortfolioPpmTrial,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(plain11[8], 11);
    let plain14 = with_revision(&plain11, 14);
    let plain_path = root.join("plain-14.lhc");
    fs::write(&plain_path, &plain14).unwrap();
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&plain_path, &limits, &options)
                .unwrap()
                .bytes,
            total
        );
        let output = root.join(format!("out-plain-{threads}"));
        lhc::extract_archive_with_options(&plain_path, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), big);
    }
    let plain_frames = frames_at(&plain14, start, big.len(), MIB);
    assert_eq!(plain_frames.len(), 10);
    assert_ne!(
        &plain14[plain_frames[0] + 4..plain_frames[0] + 12],
        LLZ_MAGIC
    );

    // 版の取り違え：archive revision を書き換える（header CRC は付け直す）と、frame revision と単位が合わず拒否する。
    assert_rejected(&root, "rev14 read as 13", &with_revision(&v14, 13), None);
    assert_rejected(&root, "rev14 read as 12", &with_revision(&v14, 12), None);
    assert_rejected(&root, "rev14 read as 11", &with_revision(&v14, 11), None);
    assert_rejected(&root, "rev14 read as 15", &with_revision(&v14, 15), None);
    // frame revision だけを書き換える（wire CRC は付け直す）。3 を 2・4 にした frame は拒否する。
    for to in [2u16, 4] {
        let mut bytes = v14.clone();
        let at = big_frames[1];
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 8..at + 4 + 10].copy_from_slice(&to.to_le_bytes());
        seal(&mut bytes[at + 4..at + 4 + length]);
        assert_rejected(
            &root,
            &format!("frame rev 3 rewritten as {to}"),
            &bytes,
            Some("LLZ1BLK"),
        );
    }

    // LLZ1BLK の entry の途中に他 family の frame（自己完結の 1MiB block）が混ざる。
    let other =
        lhc::compress_block_with_strategy(&big[..MIB], BlockStrategy::PortfolioPpmTrial).unwrap();
    for index in [1usize, 2] {
        let bytes = replace_frame(&v14, big_frames[index], &other);
        assert_rejected(
            &root,
            &format!("other family at frame {index}"),
            &bytes,
            Some("LLZ1BLK"),
        );
    }
    // 他 family の entry の途中に LLZ1BLK の frame が混ざる（最後の frame の LLZ1BLK を 1MiB block の位置へ）。
    let llz_tail = v14[big_frames[2] + 4..big_frames[2] + 4 + u32_at(&v14, big_frames[2])].to_vec();
    assert!(llz_tail.len() <= MIB + 40);
    for index in [1usize, 5, 8] {
        let bytes = replace_frame(&plain14, plain_frames[index], &llz_tail);
        assert_rejected(
            &root,
            &format!("llz in a plain entry at {index}"),
            &bytes,
            Some("outside an LLZ1BLK entry"),
        );
    }
    // 8MiB 未満の entry に LLZ1BLK が現れる。
    let bytes = replace_frame(&v14, small_frames[0], &llz_tail);
    assert_rejected_entry(&root, "llz in a small entry", &bytes, None, "small.txt");

    // LLZ1BLK の生データ長が期待値 min(残り, 4MiB) と違う（短い・長い・最後の frame が 4MiB など）。
    for (index, raw) in [
        (0usize, 4 * MIB as u32 - 1),
        (0, MIB as u32),
        (1, 4 * MIB as u32 - 1),
        (2, 4 * MIB as u32),
        (2, MIB as u32),
    ] {
        let at = big_frames[index];
        let length = u32_at(&v14, at);
        let frame = with_raw_length(&v14[at + 4..at + 4 + length], raw);
        let bytes = replace_frame(&v14, at, &frame);
        assert_rejected(
            &root,
            &format!("raw length {raw} at frame {index}"),
            &bytes,
            Some("LLZ1BLK lengths"),
        );
    }

    // frame の長さ prefix の上限：他 family の frame は 1MiB+40 まで、LLZ1BLK は 4MiB+40 まで（確保の前に拒否）。
    for (label, bytes) in [
        (
            "plain first frame 1MiB+41",
            set_prefix(&plain14, plain_frames[0], (MIB + 41) as u32),
        ),
        (
            "plain later frame 1MiB+41",
            set_prefix(&plain14, plain_frames[3], (MIB + 41) as u32),
        ),
        (
            "llz first frame 4MiB+41",
            set_prefix(&v14, big_frames[0], (4 * MIB + 41) as u32),
        ),
        (
            "llz later frame 4MiB+41",
            set_prefix(&v14, big_frames[1], (4 * MIB + 41) as u32),
        ),
        (
            "llz tail frame 1MiB+4361",
            set_prefix(&v14, big_frames[2], (MIB + 4321 + 41) as u32),
        ),
        (
            "first frame 4GiB",
            set_prefix(&v14, big_frames[0], u32::MAX),
        ),
    ] {
        assert_rejected(&root, label, &bytes, Some("block extent"));
    }

    // payload の破損（wire CRC の付け直しあり・なし）は拒否し、公開しない。wave の 1 つ目・2 つ目・最後の frame。
    for (index, &at) in big_frames.iter().enumerate() {
        let length = u32_at(&v14, at);
        for reseal in [false, true] {
            let mut broken = v14.clone();
            broken[at + 4 + 32 + (length - 32) / 2] ^= 0x24;
            if reseal {
                seal(&mut broken[at + 4..at + 4 + length]);
            }
            assert_rejected(
                &root,
                &format!("payload frame {index} reseal {reseal}"),
                &broken,
                None,
            );
        }
    }

    // LLZ1BLK は単独の block としては復号しない。
    assert!(
        lhc::decompress_block(
            &v14[big_frames[0] + 4..big_frames[0] + 4 + u32_at(&v14, big_frames[0])]
        )
        .is_err()
    );
}

// ---- revision 15（segment 4MiB、literal の混合、frame revision 4） ----

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "9MiB の符号化に時間がかかるため release で実行する"
)]
fn revision15_mix_entries_round_trip_and_reject_malformed_frames() {
    let root = root("mix");
    let big = text((9 << 20) + 4321, 0x9e37_79b9);
    let small = text(300_000, 0x1234_5678);
    let exact = text(8 << 20, 0x0bad_cafe);
    let mixed = two_kinds();
    fs::write(root.join("big.txt"), &big).unwrap();
    fs::write(root.join("small.txt"), &small).unwrap();
    fs::write(root.join("exact.txt"), &exact).unwrap();
    fs::write(root.join("mixed.bin"), &mixed).unwrap();
    let mix = BlockStrategy::LongRangeMixTrial;
    let sources = || {
        ["big.txt", "small.txt", "exact.txt", "mixed.bin"].map(|name| SourceEntry {
            path: root.join(name),
            name: name.into(),
        })
    };
    let make = |name: &str, threads: usize, memory: u64, strategy: BlockStrategy| {
        let archive = root.join(name);
        lhc::create_archive(
            &archive,
            &sources(),
            &CreateOptions {
                block_strategy: strategy,
                max_codec_memory_bytes: memory,
                threads,
                skip_fsync: true,
                ..Default::default()
            },
        )
        .map(|()| archive)
    };
    let memory = lhc::LONG_RANGE_MIX_CREATE_MEMORY_BYTES;
    // 混合表の分だけ revision 14 の見積もりより大きく、2GiB（entry の buffer を含む）に収まる。
    assert!(memory > lhc::LONG_RANGE_WIDE_CREATE_MEMORY_BYTES);
    assert!(memory + (512 << 20) <= 2 << 30);

    // codec memory が足りなければ処理前に拒否し、書庫を作らない（revision 12〜14 の予算でも足りない）。
    for short in [
        lhc::CODEC_MEMORY_BYTES,
        lhc::LONG_RANGE_CREATE_MEMORY_BYTES,
        lhc::LONG_RANGE_WIDE_CREATE_MEMORY_BYTES,
    ] {
        let refused = make("refused.lhc", 1, short, mix);
        assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
        assert!(!root.join("refused.lhc").exists());
    }

    let one = make("mix-1.lhc", 1, memory, mix).unwrap();
    let four = make("mix-4.lhc", 4, memory, mix).unwrap();
    let zero = make("mix-0.lhc", 0, memory, mix).unwrap();
    let v15 = fs::read(&one).unwrap();
    for other in [&zero, &four] {
        assert_eq!(
            v15,
            fs::read(other).unwrap(),
            "worker count must not change bytes"
        );
    }
    assert_eq!(v15[8], 15, "archive revision");

    // big は 4MiB 単位の LLZ1BLK（frame revision 4、最後だけ端数）、small は LLZ1BLK ではない、exact は 2 frame。
    let start = 32 + u32_at(&v15, 20);
    let big_frames = frames_at(&v15, start, big.len(), 4 * MIB);
    assert_eq!(big_frames.len(), 3);
    for &at in &big_frames {
        assert_eq!(&v15[at + 4..at + 12], LLZ_MAGIC);
        assert_eq!(frame_rev(&v15, at), 4);
    }
    assert_eq!(u32_at(&v15, big_frames[0] + 4 + 12), 4 * MIB, "raw length");
    assert_eq!(u32_at(&v15, big_frames[2] + 4 + 12), MIB + 4321, "tail");
    let last = *big_frames.last().unwrap();
    let small_at = last + 4 + u32_at(&v15, last) + 4;
    assert_ne!(&v15[small_at + 4..small_at + 12], LLZ_MAGIC);
    let small_frames = frames_at(&v15, small_at, small.len(), MIB);
    let last = *small_frames.last().unwrap();
    let exact_at = last + 4 + u32_at(&v15, last) + 4;
    let exact_frames = frames_at(&v15, exact_at, exact.len(), 4 * MIB);
    assert_eq!(exact_frames.len(), 2);
    let last = *exact_frames.last().unwrap();
    let mixed_at = last + 4 + u32_at(&v15, last) + 4;
    let mixed_frames = frames_at(&v15, mixed_at, mixed.len(), 4 * MIB);
    assert_eq!(mixed_frames.len(), 4, "4MiB × 3 + 1MiB");

    // method byte：frame revision 4 の LZ の frame は 1（混合なし）か 2（混合あり）で、無圧縮は 0。
    // mixed.bin は前半（literal が少なく混合で縮む）が method 2、後半（長い一致ばかり）が method 1。
    let method = |archive: &[u8], at: usize| archive[at + 4 + 10];
    assert_eq!(
        mixed_frames
            .iter()
            .map(|&at| method(&v15, at))
            .collect::<Vec<_>>(),
        [2, 2, 1, 1]
    );
    for &at in big_frames.iter().chain(&exact_frames) {
        assert!(matches!(method(&v15, at), 1 | 2));
    }
    // wave（2 frame）内の method はそろう（無圧縮の frame を除く）。
    for frames in [
        &big_frames[..2],
        &exact_frames[..],
        &mixed_frames[..2],
        &mixed_frames[2..],
    ] {
        let methods: Vec<u8> = frames
            .iter()
            .map(|&at| method(&v15, at))
            .filter(|&m| m != 0)
            .collect();
        assert!(methods.windows(2).all(|w| w[0] == w[1]), "{methods:?}");
    }

    // 一覧・検証・展開（threads 0/1/4）で元に戻る。
    let limits = Limits::default();
    let total = (big.len() + small.len() + exact.len() + mixed.len()) as u64;
    assert_eq!(lhc::list_archive(&one, &limits).unwrap().len(), 4);
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&one, &limits, &options)
                .unwrap()
                .bytes,
            total
        );
        let output = root.join(format!("out-15-{threads}"));
        lhc::extract_archive_with_options(&one, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), big);
        assert_eq!(fs::read(output.join("small.txt")).unwrap(), small);
        assert_eq!(fs::read(output.join("exact.txt")).unwrap(), exact);
        assert_eq!(fs::read(output.join("mixed.bin")).unwrap(), mixed);
    }

    // 同じ入力の revision 14 の書庫は変わらず読め、revision 15 とは相互に取り違えない。
    let wide = BlockStrategy::LongRangeWideTrial;
    let v14_path = make(
        "wide-14.lhc",
        4,
        lhc::LONG_RANGE_WIDE_CREATE_MEMORY_BYTES,
        wide,
    )
    .unwrap();
    let v14 = fs::read(&v14_path).unwrap();
    assert_eq!(v14[8], 14, "revision 14 archive");
    for threads in [0, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&v14_path, &limits, &options)
                .unwrap()
                .bytes,
            total
        );
    }
    assert_ne!(v14, v15);
    assert_rejected(&root, "rev15 read as 14", &with_revision(&v15, 14), None);
    assert_rejected(&root, "rev14 read as 15", &with_revision(&v14, 15), None);
    assert_rejected(&root, "rev15 read as 13", &with_revision(&v15, 13), None);
    assert_rejected(&root, "rev15 read as 12", &with_revision(&v15, 12), None);
    assert_rejected(&root, "rev15 read as 11", &with_revision(&v15, 11), None);
    let future = root.join("revision-20.lhc");
    fs::write(&future, with_revision(&v15, 20)).unwrap();
    assert!(lhc::list_archive(&future, &limits).is_err());
    // frame revision だけを書き換える（wire CRC は付け直す）。4 を 2・3・5 にした frame は拒否する。
    for to in [2u16, 3, 5] {
        let mut bytes = v15.clone();
        let at = big_frames[1];
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 8..at + 4 + 10].copy_from_slice(&to.to_le_bytes());
        seal(&mut bytes[at + 4..at + 4 + length]);
        assert_rejected(
            &root,
            &format!("frame rev 4 rewritten as {to}"),
            &bytes,
            Some("LLZ1BLK"),
        );
    }

    // LLZ1BLK の生データ長が期待値 min(残り, 4MiB) と違う。
    for (index, raw) in [
        (0usize, 4 * MIB as u32 - 1),
        (1, MIB as u32),
        (2, 4 * MIB as u32),
    ] {
        let at = big_frames[index];
        let length = u32_at(&v15, at);
        let frame = with_raw_length(&v15[at + 4..at + 4 + length], raw);
        let bytes = replace_frame(&v15, at, &frame);
        assert_rejected(
            &root,
            &format!("rev15 raw length {raw} at frame {index}"),
            &bytes,
            Some("LLZ1BLK lengths"),
        );
    }

    // frame の長さ prefix の上限（確保の前に拒否）。
    for (label, bytes) in [
        (
            "rev15 llz first frame 4MiB+41",
            set_prefix(&v15, big_frames[0], (4 * MIB + 41) as u32),
        ),
        (
            "rev15 llz tail frame 1MiB+4361",
            set_prefix(&v15, big_frames[2], (MIB + 4321 + 41) as u32),
        ),
        (
            "rev15 first frame 4GiB",
            set_prefix(&v15, big_frames[0], u32::MAX),
        ),
    ] {
        assert_rejected(&root, label, &bytes, Some("block extent"));
    }

    // LLZ1BLK の entry の途中に他 family の frame が混ざる、8MiB 未満の entry に LLZ1BLK が現れる。
    let other =
        lhc::compress_block_with_strategy(&big[..MIB], BlockStrategy::PortfolioPpmTrial).unwrap();
    let bytes = replace_frame(&v15, big_frames[1], &other);
    assert_rejected(
        &root,
        "rev15 other family at frame 1",
        &bytes,
        Some("LLZ1BLK"),
    );
    let llz_tail = v15[big_frames[2] + 4..big_frames[2] + 4 + u32_at(&v15, big_frames[2])].to_vec();
    let bytes = replace_frame(&v15, small_frames[0], &llz_tail);
    assert_rejected_entry(
        &root,
        "rev15 llz in a small entry",
        &bytes,
        None,
        "small.txt",
    );

    // payload の破損（wire CRC の付け直しあり・なし）は拒否し、公開しない。すべての frame で確かめる。
    for (index, &at) in big_frames.iter().enumerate() {
        let length = u32_at(&v15, at);
        for reseal in [false, true] {
            let mut broken = v15.clone();
            broken[at + 4 + 32 + (length - 32) / 2] ^= 0x24;
            if reseal {
                seal(&mut broken[at + 4..at + 4 + length]);
            }
            assert_rejected(
                &root,
                &format!("rev15 payload frame {index} reseal {reseal}"),
                &broken,
                None,
            );
        }
    }

    // method byte の拒否（wire CRC は付け直す）：method 3 以上、method を 1 と 2 で入れ替えた frame
    // （構造は通るが別の bit 列なので復号で拒否する）、frame revision 3（revision 14）の frame の method 2。
    let set_method = |archive: &[u8], at: usize, value: u8| {
        let mut bytes = archive.to_vec();
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 10] = value;
        seal(&mut bytes[at + 4..at + 4 + length]);
        bytes
    };
    // 1 と 2 の入れ替えは、literal を含む frame で確かめる（literal が無い frame は 2 つの method で同じ bit 列）。
    let plain_frame = big_frames
        .iter()
        .chain(&exact_frames)
        .copied()
        .find(|&at| method(&v15, at) == 1)
        .expect("a plain frame with literals");
    let plain_entry = if big_frames.contains(&plain_frame) {
        "big.txt"
    } else {
        "exact.txt"
    };
    for (label, at, value, text, entry) in [
        (
            "method 3",
            mixed_frames[0],
            3u8,
            Some("LLZ1BLK"),
            "mixed.bin",
        ),
        (
            "method 255",
            mixed_frames[0],
            255,
            Some("LLZ1BLK"),
            "mixed.bin",
        ),
        ("method 1 as 2", plain_frame, 2, None, plain_entry),
    ] {
        let bytes = set_method(&v15, at, value);
        assert_rejected_entry(&root, &format!("rev15 {label}"), &bytes, text, entry);
    }
    // 混合ありの frame（mixed.bin の前半）を method 1 と書き換えた frame は復号で拒否する。
    let bytes = set_method(&v15, mixed_frames[0], 1);
    assert_rejected_entry(&root, "rev15 method 2 as 1", &bytes, None, "mixed.bin");
    let v14_frames = frames_at(&v14, 32 + u32_at(&v14, 20), big.len(), 4 * MIB);
    assert_rejected(
        &root,
        "rev14 frame with method 2",
        &set_method(&v14, v14_frames[0], 2),
        Some("LLZ1BLK"),
    );

    // LLZ1BLK は単独の block としては復号しない。
    assert!(
        lhc::decompress_block(
            &v15[big_frames[0] + 4..big_frames[0] + 4 + u32_at(&v15, big_frames[0])]
        )
        .is_err()
    );
}

// ---- revision 16（segment 4MiB、literal の 16bit 確率 method 3、frame revision 5） ----

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "9MiB の符号化に時間がかかるため release で実行する"
)]
fn revision16_fine_entries_round_trip_and_reject_cross_revision() {
    let root = root("fine");
    let big = text((9 << 20) + 4321, 0x9e37_79b9);
    let small = text(300_000, 0x1234_5678);
    let exact = text(8 << 20, 0x0bad_cafe);
    let mixed = two_kinds();
    // literal ばかり（密度が上限を超える）。混合は縮んでも退けられ、16bit のほうが小さければ method 3。
    let heavy = literal_heavy(8 << 20, 0x1357_9bdf);
    fs::write(root.join("big.txt"), &big).unwrap();
    fs::write(root.join("small.txt"), &small).unwrap();
    fs::write(root.join("exact.txt"), &exact).unwrap();
    fs::write(root.join("mixed.bin"), &mixed).unwrap();
    fs::write(root.join("heavy.bin"), &heavy).unwrap();
    let fine = BlockStrategy::LongRangeFineTrial;
    let sources = || {
        [
            "big.txt",
            "small.txt",
            "exact.txt",
            "mixed.bin",
            "heavy.bin",
        ]
        .map(|name| SourceEntry {
            path: root.join(name),
            name: name.into(),
        })
    };
    let make = |name: &str, threads: usize, memory: u64, strategy: BlockStrategy| {
        let archive = root.join(name);
        lhc::create_archive(
            &archive,
            &sources(),
            &CreateOptions {
                block_strategy: strategy,
                max_codec_memory_bytes: memory,
                threads,
                skip_fsync: true,
                ..Default::default()
            },
        )
        .map(|()| archive)
    };
    let memory = lhc::LONG_RANGE_FINE_CREATE_MEMORY_BYTES;
    // 3 本目の body の分だけ revision 15 の見積もりより大きく、2GiB（entry の buffer を含む）に収まる。
    assert!(memory > lhc::LONG_RANGE_MIX_CREATE_MEMORY_BYTES);
    assert!(memory + (512 << 20) <= 2 << 30);

    // codec memory が足りなければ処理前に拒否し、書庫を作らない（revision 12〜15 の予算でも足りない）。
    for short in [
        lhc::CODEC_MEMORY_BYTES,
        lhc::LONG_RANGE_WIDE_CREATE_MEMORY_BYTES,
        lhc::LONG_RANGE_MIX_CREATE_MEMORY_BYTES,
    ] {
        let refused = make("refused.lhc", 1, short, fine);
        assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
        assert!(!root.join("refused.lhc").exists());
    }

    let one = make("fine-1.lhc", 1, memory, fine).unwrap();
    let four = make("fine-4.lhc", 4, memory, fine).unwrap();
    let zero = make("fine-0.lhc", 0, memory, fine).unwrap();
    let v16 = fs::read(&one).unwrap();
    for other in [&zero, &four] {
        assert_eq!(
            v16,
            fs::read(other).unwrap(),
            "worker count must not change bytes"
        );
    }
    assert_eq!(v16[8], 16, "archive revision");

    // 4MiB 単位の LLZ1BLK（frame revision 5）。method は frame ごとに 0〜3 のいずれかで、method 3 の frame がある。
    let start = 32 + u32_at(&v16, 20);
    let big_frames = frames_at(&v16, start, big.len(), 4 * MIB);
    assert_eq!(big_frames.len(), 3);
    let last = *big_frames.last().unwrap();
    let small_at = last + 4 + u32_at(&v16, last) + 4;
    let small_frames = frames_at(&v16, small_at, small.len(), MIB);
    let last = *small_frames.last().unwrap();
    let exact_at = last + 4 + u32_at(&v16, last) + 4;
    let exact_frames = frames_at(&v16, exact_at, exact.len(), 4 * MIB);
    let last = *exact_frames.last().unwrap();
    let mixed_at = last + 4 + u32_at(&v16, last) + 4;
    let mixed_frames = frames_at(&v16, mixed_at, mixed.len(), 4 * MIB);
    assert_eq!(mixed_frames.len(), 4, "4MiB × 3 + 1MiB");
    let last = *mixed_frames.last().unwrap();
    let heavy_at = last + 4 + u32_at(&v16, last) + 4;
    let heavy_frames = frames_at(&v16, heavy_at, heavy.len(), 4 * MIB);
    assert_eq!(heavy_frames.len(), 2);
    let method = |archive: &[u8], at: usize| archive[at + 4 + 10];
    let methods = |archive: &[u8], frames: &[usize]| {
        frames
            .iter()
            .map(|&at| method(archive, at))
            .collect::<Vec<_>>()
    };
    // 自動選択（規則 B）：mixed.bin の前半は literal が少なく混合が min(P1, P3) より 0.3% 以上小さいので method 2、
    // 後半は長い一致ばかりで 16bit が混合なしより小さくならないので method 1。heavy.bin は混合のほうが小さくても literal 密度の上限で
    // 退けられ、16bit が小さいので method 3。
    assert_eq!(methods(&v16, &mixed_frames), [2, 2, 1, 1]);
    assert_eq!(methods(&v16, &heavy_frames), [3, 3]);
    let llz: Vec<usize> = big_frames
        .iter()
        .chain(&exact_frames)
        .chain(&mixed_frames)
        .chain(&heavy_frames)
        .copied()
        .collect();
    for &at in &llz {
        assert_eq!(&v16[at + 4..at + 12], LLZ_MAGIC);
        assert_eq!(frame_rev(&v16, at), 5);
        assert!(method(&v16, at) <= 3);
    }
    assert_ne!(&v16[small_at + 4..small_at + 12], LLZ_MAGIC);

    // 一覧・検証・展開（threads 0/1/4）で元に戻る。
    let limits = Limits::default();
    let total = (big.len() + small.len() + exact.len() + mixed.len() + heavy.len()) as u64;
    assert_eq!(lhc::list_archive(&one, &limits).unwrap().len(), 5);
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&one, &limits, &options)
                .unwrap()
                .bytes,
            total
        );
        let output = root.join(format!("out-16-{threads}"));
        lhc::extract_archive_with_options(&one, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), big);
        assert_eq!(fs::read(output.join("small.txt")).unwrap(), small);
        assert_eq!(fs::read(output.join("exact.txt")).unwrap(), exact);
        assert_eq!(fs::read(output.join("mixed.bin")).unwrap(), mixed);
        assert_eq!(fs::read(output.join("heavy.bin")).unwrap(), heavy);
    }

    // revision 15 の書庫は変わらず読め、revision 16 とは相互に取り違えない。
    let mix = BlockStrategy::LongRangeMixTrial;
    let v15_path = make(
        "mix-15.lhc",
        4,
        lhc::LONG_RANGE_MIX_CREATE_MEMORY_BYTES,
        mix,
    )
    .unwrap();
    let v15 = fs::read(&v15_path).unwrap();
    assert_eq!(v15[8], 15, "revision 15 archive");
    let options = ExtractOptions {
        threads: 4,
        skip_fsync: true,
        ..Default::default()
    };
    assert_eq!(
        lhc::verify_archive_with_options(&v15_path, &limits, &options)
            .unwrap()
            .bytes,
        total
    );
    assert_ne!(v15, v16);
    assert_rejected(&root, "rev16 read as 15", &with_revision(&v16, 15), None);
    assert_rejected(&root, "rev15 read as 16", &with_revision(&v15, 16), None);
    assert_rejected(&root, "rev16 read as 14", &with_revision(&v16, 14), None);
    assert_rejected(&root, "rev16 read as 12", &with_revision(&v16, 12), None);
    assert_rejected(&root, "rev16 read as 11", &with_revision(&v16, 11), None);
    let future = root.join("revision-20.lhc");
    fs::write(&future, with_revision(&v16, 20)).unwrap();
    assert!(lhc::list_archive(&future, &limits).is_err());
    // revision 16 の書庫の header を 17 に書き換えても拒否する（frame revision 5 は revision 17 の frame ではない）。
    assert_rejected(&root, "rev16 read as 17", &with_revision(&v16, 17), None);
    // frame revision だけを書き換える（wire CRC は付け直す）。5 を 2・3・4・6 にした frame は拒否する。
    for to in [2u16, 3, 4, 6] {
        let mut bytes = v16.clone();
        let at = big_frames[1];
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 8..at + 4 + 10].copy_from_slice(&to.to_le_bytes());
        seal(&mut bytes[at + 4..at + 4 + length]);
        assert_rejected(
            &root,
            &format!("frame rev 5 rewritten as {to}"),
            &bytes,
            Some("LLZ1BLK"),
        );
    }
    // revision 15 の frame revision 4 を 5 にした frame は拒否する。
    {
        let mut bytes = v15.clone();
        let at = frames_at(&v15, 32 + u32_at(&v15, 20), big.len(), 4 * MIB)[1];
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 8..at + 4 + 10].copy_from_slice(&5u16.to_le_bytes());
        seal(&mut bytes[at + 4..at + 4 + length]);
        assert_rejected(&root, "rev15 frame rewritten as 5", &bytes, Some("LLZ1BLK"));
    }

    // method byte と予約の拒否（wire CRC は付け直す）。
    let set_method = |archive: &[u8], at: usize, value: u8| {
        let mut bytes = archive.to_vec();
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 10] = value;
        seal(&mut bytes[at + 4..at + 4 + length]);
        bytes
    };
    let set_byte = |archive: &[u8], at: usize, offset: usize| {
        let mut bytes = archive.to_vec();
        let length = u32_at(&bytes, at);
        bytes[at + 4 + offset] = 1;
        seal(&mut bytes[at + 4..at + 4 + length]);
        bytes
    };
    let fine_frame = heavy_frames[0];
    for (label, value, text) in [
        ("method 4", 4u8, Some("LLZ1BLK")),
        ("method 255", 255, Some("LLZ1BLK")),
        ("method 3 as 1", 1, None),
        ("method 3 as 2", 2, None),
    ] {
        let bytes = set_method(&v16, fine_frame, value);
        assert_rejected_entry(&root, &format!("rev16 {label}"), &bytes, text, "heavy.bin");
    }
    // 別の method の frame を 3 または 2 と書き換えた frame は復号で拒否する（method 2→3、1→3）。
    let bytes = set_method(&v16, mixed_frames[0], 3);
    assert_rejected_entry(&root, "rev16 method 2 as 3", &bytes, None, "mixed.bin");
    let bytes = set_method(&v16, big_frames[0], 3);
    assert_rejected_entry(&root, "rev16 method 1 as 3", &bytes, None, "big.txt");
    let bytes = set_method(&v16, big_frames[0], 2);
    assert_rejected_entry(&root, "rev16 method 1 as 2", &bytes, None, "big.txt");
    let bytes = set_method(&v16, mixed_frames[0], 1);
    assert_rejected_entry(&root, "rev16 method 2 as 1", &bytes, None, "mixed.bin");
    for offset in [11usize, 28, 31] {
        let bytes = set_byte(&v16, fine_frame, offset);
        assert_rejected_entry(
            &root,
            &format!("rev16 reserved {offset}"),
            &bytes,
            Some("LLZ1BLK"),
            "heavy.bin",
        );
    }
    // revision 15 の frame の method を 3 にした書庫は拒否する。
    let v15_frames = frames_at(&v15, 32 + u32_at(&v15, 20), big.len(), 4 * MIB);
    assert_rejected(
        &root,
        "rev15 frame with method 3",
        &set_method(&v15, v15_frames[0], 3),
        Some("LLZ1BLK"),
    );

    // method 3 の payload の破損（wire CRC の付け直しあり・なし）・切り詰めは拒否し、公開しない。
    let length = u32_at(&v16, fine_frame);
    for reseal in [false, true] {
        let mut broken = v16.clone();
        broken[fine_frame + 4 + 32 + (length - 32) / 2] ^= 0x24;
        if reseal {
            seal(&mut broken[fine_frame + 4..fine_frame + 4 + length]);
        }
        assert_rejected_entry(
            &root,
            &format!("rev16 fine payload reseal {reseal}"),
            &broken,
            None,
            "heavy.bin",
        );
    }
    let truncated = &v16[..fine_frame + 4 + length / 2];
    assert_rejected_entry(&root, "rev16 truncated", truncated, None, "heavy.bin");
}

// ---- revision 17（revision 16 と同じ符号、窓 128MiB、frame revision 6） ----

#[test]
fn revision17_memory_constants_are_ordered_and_within_two_gib() {
    // 窓を広げた分だけ revision 16 の見積もりより大きく、事前検査の値は 1920MiB 以下（entry の buffer は別）。
    const {
        assert!(lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES > lhc::LONG_RANGE_FINE_CREATE_MEMORY_BYTES);
        assert!(lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES <= 1920 << 20);
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "9MiB の符号化に時間がかかるため release で実行する"
)]
fn revision17_far_entries_round_trip_and_reject_cross_revision() {
    let root = root("far");
    let big = text((9 << 20) + 4321, 0x9e37_79b9);
    let small = text(300_000, 0x1234_5678);
    let mixed = two_kinds();
    let heavy = literal_heavy(8 << 20, 0x1357_9bdf);
    fs::write(root.join("big.txt"), &big).unwrap();
    fs::write(root.join("small.txt"), &small).unwrap();
    fs::write(root.join("mixed.bin"), &mixed).unwrap();
    fs::write(root.join("heavy.bin"), &heavy).unwrap();
    let far = BlockStrategy::LongRangeFarTrial;
    let sources = || {
        ["big.txt", "small.txt", "mixed.bin", "heavy.bin"].map(|name| SourceEntry {
            path: root.join(name),
            name: name.into(),
        })
    };
    let make = |name: &str, threads: usize, memory: u64, strategy: BlockStrategy| {
        let archive = root.join(name);
        lhc::create_archive(
            &archive,
            &sources(),
            &CreateOptions {
                block_strategy: strategy,
                max_codec_memory_bytes: memory,
                threads,
                skip_fsync: true,
                ..Default::default()
            },
        )
        .map(|()| archive)
    };
    let memory = lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES;

    // codec memory が足りなければ処理前に拒否し、書庫を作らない（revision 12〜16 の予算でも足りない）。
    for short in [
        lhc::CODEC_MEMORY_BYTES,
        lhc::LONG_RANGE_WIDE_CREATE_MEMORY_BYTES,
        lhc::LONG_RANGE_MIX_CREATE_MEMORY_BYTES,
        lhc::LONG_RANGE_FINE_CREATE_MEMORY_BYTES,
    ] {
        let refused = make("refused.lhc", 1, short, far);
        assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
        assert!(!root.join("refused.lhc").exists());
    }

    let one = make("far-1.lhc", 1, memory, far).unwrap();
    let four = make("far-4.lhc", 4, memory, far).unwrap();
    let zero = make("far-0.lhc", 0, memory, far).unwrap();
    let v17 = fs::read(&one).unwrap();
    for other in [&zero, &four] {
        assert_eq!(
            v17,
            fs::read(other).unwrap(),
            "worker count must not change bytes"
        );
    }
    assert_eq!(v17[8], 17, "archive revision");

    // 4MiB 単位の LLZ1BLK（frame revision 6）。
    let start = 32 + u32_at(&v17, 20);
    let big_frames = frames_at(&v17, start, big.len(), 4 * MIB);
    assert_eq!(big_frames.len(), 3);
    let last = *big_frames.last().unwrap();
    let small_at = last + 4 + u32_at(&v17, last) + 4;
    let small_frames = frames_at(&v17, small_at, small.len(), MIB);
    let last = *small_frames.last().unwrap();
    let mixed_at = last + 4 + u32_at(&v17, last) + 4;
    let mixed_frames = frames_at(&v17, mixed_at, mixed.len(), 4 * MIB);
    let last = *mixed_frames.last().unwrap();
    let heavy_at = last + 4 + u32_at(&v17, last) + 4;
    let heavy_frames = frames_at(&v17, heavy_at, heavy.len(), 4 * MIB);
    let llz: Vec<usize> = big_frames
        .iter()
        .chain(&mixed_frames)
        .chain(&heavy_frames)
        .copied()
        .collect();
    for &at in &llz {
        assert_eq!(&v17[at + 4..at + 12], LLZ_MAGIC);
        assert_eq!(frame_rev(&v17, at), 6);
        assert!(v17[at + 4 + 10] <= 3);
    }
    assert_ne!(&v17[small_at + 4..small_at + 12], LLZ_MAGIC);

    // 一覧・検証・展開（threads 0/1/4）で元に戻る。
    let limits = Limits::default();
    let total = (big.len() + small.len() + mixed.len() + heavy.len()) as u64;
    assert_eq!(lhc::list_archive(&one, &limits).unwrap().len(), 4);
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&one, &limits, &options)
                .unwrap()
                .bytes,
            total
        );
        let output = root.join(format!("out-17-{threads}"));
        lhc::extract_archive_with_options(&one, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), big);
        assert_eq!(fs::read(output.join("small.txt")).unwrap(), small);
        assert_eq!(fs::read(output.join("mixed.bin")).unwrap(), mixed);
        assert_eq!(fs::read(output.join("heavy.bin")).unwrap(), heavy);
    }

    // revision 16 の書庫は変わらず読め、revision 17 とは相互に取り違えない。窓 64MiB に収まる入力では、
    // 2 つの書庫の LLZ1BLK の payload は同じで、frame revision と wire CRC だけが違う。
    let v16_path = make(
        "fine-16.lhc",
        4,
        lhc::LONG_RANGE_FINE_CREATE_MEMORY_BYTES,
        BlockStrategy::LongRangeFineTrial,
    )
    .unwrap();
    let v16 = fs::read(&v16_path).unwrap();
    assert_eq!(v16[8], 16, "revision 16 archive");
    let options = ExtractOptions {
        threads: 4,
        skip_fsync: true,
        ..Default::default()
    };
    assert_eq!(
        lhc::verify_archive_with_options(&v16_path, &limits, &options)
            .unwrap()
            .bytes,
        total
    );
    assert_eq!(v16.len(), v17.len());
    for &at in &llz {
        let length = u32_at(&v17, at);
        assert_eq!(length, u32_at(&v16, at));
        assert_eq!(frame_rev(&v16, at), 5);
        assert_eq!(
            v16[at + 4 + 32..at + 4 + length],
            v17[at + 4 + 32..at + 4 + length],
            "same body"
        );
    }
    assert_rejected(&root, "rev17 read as 16", &with_revision(&v17, 16), None);
    assert_rejected(&root, "rev16 read as 17", &with_revision(&v16, 17), None);
    assert_rejected(&root, "rev17 read as 15", &with_revision(&v17, 15), None);
    assert_rejected(&root, "rev17 read as 12", &with_revision(&v17, 12), None);
    assert_rejected(&root, "rev17 read as 11", &with_revision(&v17, 11), None);
    // revision 17 の書庫の header を 18 に書き換えても拒否する（frame revision 6 は revision 18 の frame ではない）。
    assert_rejected(&root, "rev17 read as 18", &with_revision(&v17, 18), None);
    let future = root.join("revision-20.lhc");
    fs::write(&future, with_revision(&v17, 20)).unwrap();
    assert!(lhc::list_archive(&future, &limits).is_err());
    // frame revision だけを書き換える（wire CRC は付け直す）。6 を 2・3・4・5・7 にした frame は拒否する。
    for to in [2u16, 3, 4, 5, 7] {
        let mut bytes = v17.clone();
        let at = big_frames[1];
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 8..at + 4 + 10].copy_from_slice(&to.to_le_bytes());
        seal(&mut bytes[at + 4..at + 4 + length]);
        assert_rejected(
            &root,
            &format!("frame rev 6 rewritten as {to}"),
            &bytes,
            Some("LLZ1BLK"),
        );
    }
    // revision 16 の frame revision 5 を 6 にした frame は拒否する。
    {
        let mut bytes = v16.clone();
        let at = big_frames[1];
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 8..at + 4 + 10].copy_from_slice(&6u16.to_le_bytes());
        seal(&mut bytes[at + 4..at + 4 + length]);
        assert_rejected(&root, "rev16 frame rewritten as 6", &bytes, Some("LLZ1BLK"));
    }
    // method byte の拒否（wire CRC は付け直す）。revision 17 も method 0〜3 だけを許す。
    let set_method = |archive: &[u8], at: usize, value: u8| {
        let mut bytes = archive.to_vec();
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 10] = value;
        seal(&mut bytes[at + 4..at + 4 + length]);
        bytes
    };
    for value in [4u8, 255] {
        assert_rejected_entry(
            &root,
            &format!("rev17 method {value}"),
            &set_method(&v17, heavy_frames[0], value),
            Some("LLZ1BLK"),
            "heavy.bin",
        );
    }
    // payload の破損・切り詰めは拒否し、公開しない。
    let fine_frame = heavy_frames[0];
    let length = u32_at(&v17, fine_frame);
    let mut broken = v17.clone();
    broken[fine_frame + 4 + 32 + (length - 32) / 2] ^= 0x24;
    assert_rejected_entry(&root, "rev17 payload", &broken, None, "heavy.bin");
    let truncated = &v17[..fine_frame + 4 + length / 2];
    assert_rejected_entry(&root, "rev17 truncated", truncated, None, "heavy.bin");
}

// ---- revision 18（revision 17 に行の中の位置の文脈つきの method 4、frame revision 7） ----

/// 行頭の空白・数字・語が並ぶログ風の入力（行の中の位置の文脈で制御記号が縮み、literal は数字が中心）。
fn log_lines(len: usize, seed: u32) -> Vec<u8> {
    let words = [
        "INFO",
        "WARN",
        "dfs.DataNode",
        "PacketResponder",
        "terminating",
        "Received",
        "block",
        "of",
        "size",
        "from",
    ];
    let mut x = seed;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x
    };
    let mut out = Vec::with_capacity(len + 256);
    while out.len() < len {
        let r = next();
        let indent = (r % 3) as usize * 2;
        out.extend(std::iter::repeat_n(b' ', indent));
        out.extend_from_slice(
            format!(
                "{:06} {:06} {} {} {}: blk_{} {} {}\n",
                81_109 + r % 3,
                203000 + (r >> 4) % 1000,
                100 + (r >> 8) % 400,
                words[(r >> 12) as usize % words.len()],
                words[(r >> 16) as usize % words.len()],
                next() % 1_000_000_000,
                words[(r >> 20) as usize % words.len()],
                next() % 70_000_000,
            )
            .as_bytes(),
        );
    }
    out.truncate(len);
    out
}

#[test]
fn revision18_memory_constants_are_ordered_and_within_two_gib() {
    // 事前検査の値と配分は revision 17 と同じ（4 本目の body は固定の見積もりの余裕に収まる）で、
    // 2032MiB（entry の buffer を含む上限）以下。
    const {
        assert!(
            lhc::LONG_RANGE_LINE_CREATE_MEMORY_BYTES == lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES
        );
        assert!(lhc::LONG_RANGE_LINE_CREATE_MEMORY_BYTES <= 1920 << 20);
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "9MiB の符号化に時間がかかるため release で実行する"
)]
fn revision18_line_entries_round_trip_and_reject_cross_revision() {
    let root = root("line");
    let big = text((9 << 20) + 4321, 0x9e37_79b9);
    let small = text(300_000, 0x1234_5678);
    let mixed = two_kinds();
    let heavy = literal_heavy(8 << 20, 0x1357_9bdf);
    let lines = log_lines((9 << 20) + 777, 0x2468_ace1);
    let names = [
        "big.txt",
        "small.txt",
        "mixed.bin",
        "heavy.bin",
        "lines.log",
    ];
    // 各 entry の長さと frame の単位（8MiB 未満は 1MiB の block）。
    let shape = [
        (big.len(), 4 * MIB),
        (small.len(), MIB),
        (mixed.len(), 4 * MIB),
        (heavy.len(), 4 * MIB),
        (lines.len(), 4 * MIB),
    ];
    for (name, data) in names.iter().zip([&big, &small, &mixed, &heavy, &lines]) {
        fs::write(root.join(name), data).unwrap();
    }
    let sources = || {
        names.map(|name| SourceEntry {
            path: root.join(name),
            name: name.into(),
        })
    };
    let make = |name: &str, threads: usize, memory: u64, strategy: BlockStrategy| {
        let archive = root.join(name);
        lhc::create_archive(
            &archive,
            &sources(),
            &CreateOptions {
                block_strategy: strategy,
                max_codec_memory_bytes: memory,
                threads,
                skip_fsync: true,
                ..Default::default()
            },
        )
        .map(|()| archive)
    };
    let line = BlockStrategy::LongRangeLineTrial;
    let memory = lhc::LONG_RANGE_LINE_CREATE_MEMORY_BYTES;

    // codec memory が足りなければ処理前に拒否し、書庫を作らない（revision 16 までの予算と、1 byte 足りない予算）。
    // revision 18 の予算は revision 17 と同じ（method 4 の model は作成の枠に収まる）ので、17 の予算は足りる。
    assert_eq!(memory, lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES);
    for short in [
        lhc::CODEC_MEMORY_BYTES,
        lhc::LONG_RANGE_FINE_CREATE_MEMORY_BYTES,
        memory - 1,
    ] {
        let refused = make("refused.lhc", 1, short, line);
        assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
        assert!(!root.join("refused.lhc").exists());
    }

    let one = make("line-1.lhc", 1, memory, line).unwrap();
    let four = make("line-4.lhc", 4, memory, line).unwrap();
    let zero = make("line-0.lhc", 0, memory, line).unwrap();
    let v18 = fs::read(&one).unwrap();
    for other in [&zero, &four] {
        assert_eq!(
            v18,
            fs::read(other).unwrap(),
            "worker count must not change bytes"
        );
    }
    assert_eq!(v18[8], 18, "archive revision");
    let far = make(
        "far-17.lhc",
        4,
        lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES,
        BlockStrategy::LongRangeFarTrial,
    )
    .unwrap();
    let v17 = fs::read(&far).unwrap();
    assert_eq!(v17[8], 17, "revision 17 archive");

    // entry ごとの frame の位置（長さ prefix の位置）。
    let positions = |archive: &[u8]| {
        let mut at = 32 + u32_at(archive, 20);
        let mut all = Vec::new();
        for (len, unit) in shape {
            let frames = frames_at(archive, at, len, unit);
            let last = *frames.last().unwrap();
            // 次の entry の最初の frame は、最後の frame の後ろ（長さ prefix と frame）と entry の末尾 4B の先。
            at = last + 4 + u32_at(archive, last) + 4;
            all.push(frames);
        }
        all
    };
    let p18 = positions(&v18);
    let p17 = positions(&v17);
    let mut chosen = 0usize;
    for (entry, (f18, f17)) in p18.iter().zip(&p17).enumerate() {
        assert_eq!(f18.len(), f17.len(), "entry {entry}");
        for (k, (&a, &b)) in f18.iter().zip(f17).enumerate() {
            let (l18, l17) = (u32_at(&v18, a), u32_at(&v17, b));
            let (x, y) = (&v18[a + 4..a + 4 + l18], &v17[b + 4..b + 4 + l17]);
            if &x[..8] != LLZ_MAGIC {
                assert_eq!(x, y, "small entry {entry} frame {k} is the same");
                continue;
            }
            assert_eq!(u16::from_le_bytes([x[8], x[9]]), 7, "frame revision");
            assert_eq!(u16::from_le_bytes([y[8], y[9]]), 6);
            assert!(x[10] <= 4);
            // どの frame も revision 17 より大きくならない。
            assert!(l18 <= l17, "entry {entry} frame {k}: {l18} > {l17}");
            if x[10] == 4 {
                chosen += 1;
                // method 4 は、revision 17 の frame（実効長 S17）より 0.3% 以上小さいときだけ。
                let (s17, p4) = (l17 - 32, l18 - 32);
                assert!((s17 - p4) * 1000 >= 3 * s17, "entry {entry} frame {k}");
            } else {
                // method 1〜3（と無圧縮）の frame は revision 17 と header の frame revision と wire CRC 以外が同じ。
                assert_eq!(x[10], y[10], "method of entry {entry} frame {k}");
                assert_eq!(&x[12..24], &y[12..24]);
                assert_eq!(&x[32..], &y[32..], "same body");
            }
        }
    }
    assert!(chosen > 0, "log lines must choose method 4");
    // ログ風の入力の frame は method 4 を選ぶ。
    let method_of = |at: usize| v18[at + 4 + 10];
    let line_frames = &p18[4];
    assert!(line_frames.iter().any(|&at| method_of(at) == 4));
    for &at in p18[0]
        .iter()
        .chain(&p18[2])
        .chain(&p18[3])
        .chain(line_frames)
    {
        assert_eq!(&v18[at + 4..at + 12], LLZ_MAGIC);
        assert_eq!(frame_rev(&v18, at), 7);
    }

    // 一覧・検証・展開（threads 0/1/4）で元に戻る。
    let limits = Limits::default();
    let total: usize = shape.iter().map(|(len, _)| len).sum();
    assert_eq!(lhc::list_archive(&one, &limits).unwrap().len(), 5);
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        assert_eq!(
            lhc::verify_archive_with_options(&one, &limits, &options)
                .unwrap()
                .bytes,
            total as u64
        );
        let output = root.join(format!("out-18-{threads}"));
        lhc::extract_archive_with_options(&one, &output, &limits, &options).unwrap();
        for (name, data) in names.iter().zip([&big, &small, &mixed, &heavy, &lines]) {
            assert_eq!(&fs::read(output.join(name)).unwrap(), data, "{name}");
        }
    }

    for to in [17u8, 16, 15, 12, 11] {
        assert_rejected_entry(
            &root,
            &format!("rev18 read as {to}"),
            &with_revision(&v18, to),
            None,
            "lines.log",
        );
    }
    let future = root.join("revision-20.lhc");
    fs::write(&future, with_revision(&v18, 20)).unwrap();
    assert!(lhc::list_archive(&future, &limits).is_err());
    // frame revision だけを書き換える（wire CRC は付け直す）。7 を 2〜6・8 にした frame は拒否する。
    let target = p18[4][1];
    for to in [2u16, 3, 4, 5, 6, 8] {
        let mut bytes = v18.clone();
        let length = u32_at(&bytes, target);
        bytes[target + 4 + 8..target + 4 + 10].copy_from_slice(&to.to_le_bytes());
        seal(&mut bytes[target + 4..target + 4 + length]);
        assert_rejected_entry(
            &root,
            &format!("frame rev 7 rewritten as {to}"),
            &bytes,
            Some("LLZ1BLK"),
            "lines.log",
        );
    }
    // method byte：5 以上は拒否する（wire CRC は付け直す）。
    let set_method = |at: usize, value: u8| {
        let mut bytes = v18.clone();
        let length = u32_at(&bytes, at);
        bytes[at + 4 + 10] = value;
        seal(&mut bytes[at + 4..at + 4 + length]);
        bytes
    };
    for value in [5u8, 6, 255] {
        assert_rejected_entry(
            &root,
            &format!("rev18 method {value}"),
            &set_method(target, value),
            Some("LLZ1BLK"),
            "lines.log",
        );
    }
    // method 4 の frame を method 3 とみなす、method 1〜3 の frame を method 4 とみなす取り違えは、復号で拒否する。
    let method4 = *line_frames.iter().find(|&&at| method_of(at) == 4).unwrap();
    assert_rejected_entry(
        &root,
        "rev18 method 4 read as 3",
        &set_method(method4, 3),
        None,
        "lines.log",
    );
    let plain = *p18[3]
        .iter()
        .find(|&&at| (1..=3).contains(&method_of(at)))
        .unwrap();
    assert_rejected_entry(
        &root,
        "rev18 method 3 read as 4",
        &set_method(plain, 4),
        None,
        "heavy.bin",
    );
    // payload の破損・切り詰めは拒否し、公開しない。
    let length = u32_at(&v18, method4);
    let mut broken = v18.clone();
    broken[method4 + 4 + 32 + (length - 32) / 2] ^= 0x24;
    assert_rejected_entry(&root, "rev18 payload", &broken, None, "lines.log");
    let truncated = &v18[..method4 + 4 + length / 2];
    assert_rejected_entry(&root, "rev18 truncated", truncated, None, "lines.log");
}

/// 参照距離が 64MiB を超える入力（約 76MiB、作成に約 1.4GiB）で revision 17 が往復し、revision 16 より小さくなる。
/// 遅くメモリを使うので通常は実行しない（`cargo test --release --test lhc_long_e2e -- --ignored`）。
#[test]
#[ignore = "約 76MiB の符号化に時間とメモリ（約 1.4GiB）を使うため通常は実行しない"]
fn revision17_far_references_beyond_sixty_four_mib_round_trip() {
    let root = root("far-window");
    // 先頭の 6MiB の乱数的なテキストを、約 70MiB 離れた位置に写す（64MiB 超、128MiB 未満の距離）。
    let head = text(6 << 20, 0x0f0f_1234);
    let filler = text(70 << 20, 0xabcd_9876);
    let mut data = head.clone();
    data.extend_from_slice(&filler);
    data.extend_from_slice(&head);
    fs::write(root.join("big.txt"), &data).unwrap();
    fs::write(root.join("small.txt"), b"x").unwrap();
    let limits = Limits::default();
    let mut sizes = Vec::new();
    for (name, strategy, memory) in [
        (
            "far.lhc",
            BlockStrategy::LongRangeFarTrial,
            lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES,
        ),
        (
            "fine.lhc",
            BlockStrategy::LongRangeFineTrial,
            lhc::LONG_RANGE_FINE_CREATE_MEMORY_BYTES,
        ),
    ] {
        let archive = create_with(&root, name, 4, memory, strategy).unwrap();
        sizes.push(fs::metadata(&archive).unwrap().len());
        let options = ExtractOptions {
            threads: 4,
            skip_fsync: true,
            ..Default::default()
        };
        let output = root.join(format!("out-{name}"));
        lhc::extract_archive_with_options(&archive, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), data);
    }
    assert!(sizes[0] < sizes[1], "far {} fine {}", sizes[0], sizes[1]);
}

/// 同じ入力（約 76MiB）で revision 18 が往復し、revision 17 より大きくならず、revision 16 より小さくなる。
/// 遅くメモリを使うので通常は実行しない（`cargo test --release --test lhc_long_e2e -- --ignored`）。
#[test]
#[ignore = "約 76MiB の符号化に時間とメモリ（約 1.4GiB）を使うため通常は実行しない"]
fn revision18_line_references_beyond_sixty_four_mib_round_trip() {
    let root = root("line-window");
    let head = text(6 << 20, 0x0f0f_1234);
    let filler = text(70 << 20, 0xabcd_9876);
    let mut data = head.clone();
    data.extend_from_slice(&filler);
    data.extend_from_slice(&head);
    fs::write(root.join("big.txt"), &data).unwrap();
    fs::write(root.join("small.txt"), b"x").unwrap();
    let limits = Limits::default();
    let mut sizes = Vec::new();
    for (name, strategy, memory) in [
        (
            "line.lhc",
            BlockStrategy::LongRangeLineTrial,
            lhc::LONG_RANGE_LINE_CREATE_MEMORY_BYTES,
        ),
        (
            "far.lhc",
            BlockStrategy::LongRangeFarTrial,
            lhc::LONG_RANGE_FAR_CREATE_MEMORY_BYTES,
        ),
        (
            "fine.lhc",
            BlockStrategy::LongRangeFineTrial,
            lhc::LONG_RANGE_FINE_CREATE_MEMORY_BYTES,
        ),
    ] {
        let archive = create_with(&root, name, 4, memory, strategy).unwrap();
        sizes.push(fs::metadata(&archive).unwrap().len());
        let options = ExtractOptions {
            threads: 4,
            skip_fsync: true,
            ..Default::default()
        };
        let output = root.join(format!("out-{name}"));
        lhc::extract_archive_with_options(&archive, &output, &limits, &options).unwrap();
        assert_eq!(fs::read(output.join("big.txt")).unwrap(), data);
    }
    assert!(sizes[0] <= sizes[1], "line {} far {}", sizes[0], sizes[1]);
    assert!(sizes[1] < sizes[2], "far {} fine {}", sizes[1], sizes[2]);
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

#[test]
fn revision19_memory_constant_matches_revision18() {
    const {
        assert!(
            lhc::LONG_RANGE_RAW_CREATE_MEMORY_BYTES == lhc::LONG_RANGE_LINE_CREATE_MEMORY_BYTES
        );
    }
}

#[test]
#[cfg_attr(debug_assertions, ignore = "slow without optimizations")]
fn revision19_raw_chunks_round_trip_and_reject_corruption() {
    let root = root("raw-chunks");
    let lines = log_lines((8 << 20) + 777, 0x2468_ace1);
    let mut mixed = log_lines((9 << 20) + 4321, 0x1357_2468);
    mixed[1_000_003..2_500_000].copy_from_slice(&noise(1_499_997, 0x1234_5678_9abc_def1));
    let incompressible = noise(8 << 20, 77);
    let small = text(300_000, 0x1234_5678);
    let files = [
        ("lines.log", &lines, 4 * MIB),
        ("mixed.bin", &mixed, 4 * MIB),
        ("noise.bin", &incompressible, 4 * MIB),
        ("small.txt", &small, MIB),
    ];
    for (name, data, _) in files {
        fs::write(root.join(name), data).unwrap();
    }
    let make = |name: &str, threads: usize, memory: u64, strategy: BlockStrategy| {
        let archive = root.join(name);
        let sources = files.map(|(name, _, _)| SourceEntry {
            path: root.join(name),
            name: name.into(),
        });
        lhc::create_archive(
            &archive,
            &sources,
            &CreateOptions {
                block_strategy: strategy,
                max_codec_memory_bytes: memory,
                threads,
                skip_fsync: true,
                ..Default::default()
            },
        )
        .map(|()| archive)
    };
    let raw = BlockStrategy::LongRangeRawTrial;
    let memory = lhc::LONG_RANGE_RAW_CREATE_MEMORY_BYTES;
    let refused = make("refused.lhc", 1, memory - 1, raw);
    assert!(matches!(refused, Err(Error::Limit(_))), "{refused:?}");
    assert!(!root.join("refused.lhc").exists());

    let one = make("raw-1.lhc", 1, memory, raw).unwrap();
    let v19 = fs::read(&one).unwrap();
    for threads in [0usize, 4] {
        let other = make(&format!("raw-{threads}.lhc"), threads, memory, raw).unwrap();
        assert!(fs::read(other).unwrap() == v19, "{threads} threads");
    }
    assert_eq!(v19[8], 19);
    let line = make("line.lhc", 4, memory, BlockStrategy::LongRangeLineTrial).unwrap();
    let v18 = fs::read(line).unwrap();

    let positions = |archive: &[u8]| {
        let mut at = 32 + u32_at(archive, 20);
        files.map(|(_, data, unit)| {
            let frames = frames_at(archive, at, data.len(), unit);
            let last = *frames.last().unwrap();
            at = last + 4 + u32_at(archive, last) + 4;
            frames
        })
    };
    let (p19, p18) = (positions(&v19), positions(&v18));
    let flag = |at: usize| v19[at + 4 + 11];
    let method = |at: usize| v19[at + 4 + 10];
    for (&a, &b) in p19[0].iter().zip(&p18[0]) {
        let length = u32_at(&v19, a);
        assert_eq!(length, u32_at(&v18, b));
        assert_eq!(frame_rev(&v19, a), 8);
        let (x, y) = (&v19[a + 4..a + 4 + length], &v18[b + 4..b + 4 + length]);
        assert_eq!(x[10..24], y[10..24]);
        assert!(x[32..] == y[32..]);
    }
    assert!(p19[1].iter().any(|&at| flag(at) == 1));
    assert!(p19[2].iter().all(|&at| method(at) == 0 && flag(at) == 0));
    assert_ne!(&v19[p19[3][0] + 4..p19[3][0] + 12], LLZ_MAGIC);

    let limits = Limits::default();
    for threads in [0, 1, 4] {
        let options = ExtractOptions {
            threads,
            skip_fsync: true,
            ..Default::default()
        };
        lhc::verify_archive_with_options(&one, &limits, &options).unwrap();
        let output = root.join(format!("out-19-{threads}"));
        lhc::extract_archive_with_options(&one, &output, &limits, &options).unwrap();
        for (name, data, _) in files {
            assert!(&fs::read(output.join(name)).unwrap() == data, "{name}");
        }
    }

    for to in [18u8, 17, 14, 12, 11] {
        let label = format!("rev19 read as {to}");
        assert_rejected(&root, &label, &with_revision(&v19, to), None);
    }
    assert_rejected(&root, "rev18 read as 19", &with_revision(&v18, 19), None);

    let target = *p19[1].iter().find(|&&at| flag(at) == 1).unwrap();
    let edited = |edit: &dyn Fn(&mut [u8])| {
        let mut bytes = v19.clone();
        let length = u32_at(&bytes, target);
        edit(&mut bytes[target + 4..target + 4 + length]);
        seal(&mut bytes[target + 4..target + 4 + length]);
        bytes
    };
    for (label, bytes) in [
        ("flag 2", edited(&|f| f[11] = 2)),
        ("flag on a stored frame", edited(&|f| f[10] = 0)),
        ("empty table", edited(&|f| f[32..64].fill(0))),
        ("full table", edited(&|f| f[32..64].fill(255))),
    ] {
        assert_rejected_entry(&root, label, &bytes, Some("LLZ1BLK"), "mixed.bin");
    }
    for (label, bytes) in [
        ("flag cleared", edited(&|f| f[11] = 0)),
        ("raw data", edited(&|f| f[64 + 100] ^= 1)),
        ("body", edited(&|f| *f.last_mut().unwrap() ^= 0x24)),
    ] {
        assert_rejected_entry(&root, label, &bytes, None, "mixed.bin");
    }
    let truncated = &v19[..target + 4 + 32 + 1000];
    assert_rejected_entry(&root, "truncated", truncated, None, "mixed.bin");
}
