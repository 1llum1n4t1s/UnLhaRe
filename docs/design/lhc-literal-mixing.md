# LHC 長距離LZのliteral混合と16bit確率（revision 15・16）

[長距離LZ](lhc-long-range-lz.md)のrevision 14の構成に、literalの予測を強める方式を加える。どの方式を使ったかはframeのmethodで示す。

| method | literalの符号化 | 使えるframe revision |
| --- | --- | --- |
| 1 | 混合なし | 4以降 |
| 2 | `LitMix`による混合 | 4以降 |
| 3 | 節ごとの16bit確率（移動量6） | 5以降 |

method 0〜2のbit列はframe revision 4と5で同じ。

## revision 15（`LongRangeMixTrial`、frame revision 4）

- `Layout.mix`で選び、距離slot文脈の長さ8区分と`longlz/mix.rs`の`LitMix`を加える。`LitMix`はLZMAのliteral確率と直前1byte文脈の確率を整数のstretch/squashで混合し、`rc.rs`の`bit12`で12bit確率を符号化する。予測・符号化・更新は符号化側と復号側で同じ`LitMix::bit`を通す。
- 復号の`decode_segment`はconst generic（`NEAR`、`WIDE`、`LIT: u8`）で単相化する。method 1は混合のmodelを持たず、revision 14並みに速い。
- 符号化はparse 1回で、`rc.rs`の`DualEnc`が同じ記号列を2本のrange符号器へ書く。literal以外は更新を1回にする`bit_fixed`を使い、literalは混合なし側を先に書いてから`LitMix`を通す。
- `encode_blocks_with`のsinkが番号順の`SegOut`をwave（2 segment）ごとにそろえ、`choose_mix`がmethodを選ぶ。混合を選ぶ条件は、実効長の合計で0.3%以上縮み、混合するframeのliteralが生データ8byteあたり1個以下であること。
- 展開の`pipeline.rs`は、受け取ったblockを`Segment`（worker出力の`Arc<Vec<u8>>`）として複製せず履歴へ足す。次のwaveが履歴待ちの間はwaveの残りのblockも先に受け取ってから次のwaveを投入し、CRCと書込みをその後に書庫順で行う。

診断用の選択の強制（`LLZ_MIX_CHOICE`）とwaveごとの記録（`LLZ_WAVE_LOG`）は、既定で無効のcargo feature `llz-diag`のビルドだけが環境変数を読む。試作（`examples/longlz`の`--lit 1 --wide 1`と`--wide 1`）とはsegment payloadのbyte一致で照合する。

## revision 16（`LongRangeFineTrial`、frame revision 5）

- `Layout.fine`で選び、method 3を加える。`rc.rs`の`bit16`が`p>>4`を`bit12`へ渡す。
- 復号は`decode_segment`の`LIT`定数（0＝LZMA、1＝混合、2＝16bit）で分岐し、frameのmethodごとに選ぶ。
- 作成は`TriEnc`が11bit確率を共有して3本のbodyを同時に書く。`pick_method16`は、method 1と3の小さいほうに対して`choose_mix`と同じ条件を満たすときだけmethod 2を選び、そうでなければ小さいほう（同値は1）を選ぶ。この選択はencoderの方針で、形式の規則ではない。
- 作成memoryの見積もりは`CREATE_MEMORY_BYTES_FINE`（1520MiB）。

### 未見集合での判定

測定前に固定した未見5集合（各200MiB、7-Zip LZMA2 `-mx9`比、9往復中央値）の総合判定は不合格。全回byte一致し、展開は全集合で3.0倍以内だったが、hdfs（サイズ0.964倍・作成2.08倍）とenwikisource（サイズ0.954倍）がサイズ0.95倍以下・作成2.0倍以内の基準を外れた。この集合は既見扱いとする。記録の正本は[unseen5](../../UnLhaRe/experiments/khc/UNSEEN5_20261213.md)。
