# LHC の実験用 archive revision

既定の作成はrevision 1（MDL）で、以下は明示指定でだけ作る開発用候補。wireの正本は[LHC形式仕様](../../UnLhaRe/LHC_FORMAT.md)。

独自形式の開発版はRust `src/lhc/` に統合し、LHAのMethod/Entry/C ABIと独立させる。[LHC1形式仕様](../../UnLhaRe/LHC_FORMAT.md)は独立archive/block magic、version、整数decode、費用込み静的モデル、1MiB bounded block/stored、CRC、manifest制限を規定する。`src/lhc/block/` は検証済み実験から必要部分だけを独立portし、製品からexperimentsへのpath依存はない。containerは既存directoryのroot/beneath nofollow、readerのstaging/no-replace、writerのsource identity helperを再利用する。directory収集はlibの共通helperを保持root付きで使う。新API/CLIの完全復元・実費一致はWindows x64で確認し、比較性能・3環境nativeは未完了。先行研究との関係と未採用の量子手法は[方式選定](../../UnLhaRe/experiments/khc/RESEARCH_SELECTION_20261005.md)を参照。

各候補は既知原理の再実装・組合せであり、調整用データ上の改善を独自原理・未見優位・7-Zip総合達成と取り違えない。既定revision 1と既存revisionの読取経路は維持する。

- **revision 2〜8**（`HybridTrial`/`BinaryAdaptive`、`RecordTrial`、`Gather32Trial`、`Delta16Trial`、`RecordAdaptiveTrial`）: 有界LZ・KRS record・gather32・delta16・class適応CDFの試行。詳細と検証状況は[ブロック単位試行](lhc-block-trial-revisions.md)。
- **KCS1 encoder**: 因果Voter走査の有界記録を再生してframeを作る。wireと順位は不変。[空間符号化encoder](lhc-spatial-encoder.md)。
- **revision 11**（`PortfolioPpmTrial`）: revision 10の4候補にPPMII完全frame `LPM1BLK`を加え、厳密に短い場合だけ採用する。[PPMII候補](lhc-portfolio-ppm.md)。
- **revision 12〜19**（`LongRangeTrial`〜`LongRangeRawTrial`）: 8MiB以上のentryを長距離LZ `LLZ1BLK`で格納し、近傍符号・4MiB segment・literal混合・16bit確率のliteral・128MiB窓・行の中の位置の文脈（制御記号）・縮まない塊の無圧縮格納を段階的に加える。[長距離LZ](lhc-long-range-lz.md)。
