# LHC 長距離LZの128MiB窓（revision 17）

`LongRangeFarTrial`は[長距離LZ](lhc-long-range-lz.md)の参照距離を128MiB未満へ広げる。frame revisionは6で、bit列とmethodは[revision 16](lhc-literal-mixing.md)のframe revision 5と同じ。

窓は形式の値`Layout.window`（revision 12〜16は64MiB、17〜19は128MiB）で、復号の距離検査と履歴の保持（`history_start`、窓＋wave＝136MiB）はこれに従う。

## 作成のmemory計画

`plan_for(layout, threads, len)`がentry長Lから次の値を決め、entryのbufferを含めて2032MiB以内に収める。事前検査は`CREATE_MEMORY_BYTES_FAR`（1920MiB）。

- 符号化の窓W(L): L≦256MiBなら`min(128MiB, max(L, 64KiB))`、超えれば64MiB。
- 一致置き場P(L): `min(640MiB, 2032MiB−360MiB−L−8(W+1MiB))`、下限384MiB。

WはLだけで決まり、Pとworker数は成功した出力に影響しない。

## 一致置き場の上限

一致置き場の1件は5B（`par.rs`の`Packed`）で、`dist | (len−2)<<27`の下位40bitを持つ。距離−1を27bitに収めるため、窓は128MiB以下に限る。

`over`の`growth`は探索単位×16×5B＋threads×chunk（128Ki件×5B＝0.625MiB）。全位置が16件になる最悪の場合に必要な量は、worker数をTとして次の合計になる。

- parse後に残る最大3探索単位: 240MiB
- 端数chunk: 0.625MiB×T
- growth: 80MiB＋0.625MiB×T

合計320MiB＋1.25T MiBは、最大のT＝16（`MAX_CREATE_WORKERS`）でも340MiBで、Pの下限384MiBに収まる。したがって、一致量・worker数によらず置き場の上限で作成は失敗しない。失敗の経路`Error::Unsupported("LHC long-range encode: …")`は他のplan向けに残る。

## 既知の欠点

- Pが小さいと、`over`判定による早めのparseで並列度が下がりうる。
- 作成の木（`son`・`head4`・`index`）の確保失敗はabortになる。木は最大約1032MiBとrevision 16の倍で、起きやすい。
- 出力を切り詰めて64MiB窓で符号化し直す戻り道は実装していない。

## 実測（16入力）

- サイズは7-Zip比0.778〜0.961で、全入力がrevision 16以下。
- 作成peak commitは最大1862MiB（256MiBちょうどの入力）。展開のpeak working setは約142〜147MiB（revision 16は約78〜84MiB）。
- 作成はrevision 16より遅い。主因は窓でなくP(L)の縮小による早めのparse。15〜35%の差は1件8Bの時点の値で、5B化により200MiBの入力は5〜28%短縮したが、revision 16との差は再測していない。

詳細は[revision 17の記録](../../UnLhaRe/experiments/khc/REVISION17_20261213.md)。
