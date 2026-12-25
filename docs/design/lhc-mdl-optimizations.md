# LHC の MDL モデル表と decoder の実装最適化

開発版LHCのMDLモデル表は、852rootの各1024履歴でCDFがすべて同じ場合に12B descriptorへまとめ、可変rootだけdense行を保持する。Readerの全モデル検査・high履歴反転・整数CDF・wire・CRCを維持する。全可変の保持6989848Bと構築追加4222622Bは別に計上する。旧新全CDF/最大分割/既存9E2E/公開API両順の同frame・相互復号、観測展開メモリ削減と小幅な時間短縮は[モデル表の評価](../../UnLhaRe/experiments/khc/forest-layout/PUBLIC_RESULT_20261006.md)へ記録する。全入力の高速化や全処理peak半減、7-Zip優位の証拠ではない。

開発版LHCのMDL decoderは、256/257 alphabetの固定grammarを片側2000BのCompactTreeへ検査付きで変換し、同じnodeからdynamic prefix/class/childを参照する。padding除外、lo256、terminal/node識別、k1含む履歴更新とCDF/境界/CRC検査を維持する。構築時の旧Tree一時領域は別途必要。旧版との同frame・相互復号、既存9E2Eと両順で約6.9〜7.0%の展開時間短縮を[固定grammar表の評価](../../UnLhaRe/experiments/khc/compact-grammar/RESULT_20261005.md)へ記録する。形式不変の実装最適化であり、7-Zip優位の証拠ではない。

開発版LHCのMDL grammarは、walk開始時に固定256/257 tokenのnode/class/child/terminal経路を最大8stepで構築する。動的limitによるprefixだけを各branchで計算し、全classの履歴更新（k1を含む）を維持する。encoderはterminal通知を利用し、形式・モデル・decoderのアルゴリズムを変更しない。追加scratch予約64KiB。旧版との出力一致と既存9E2E、圧縮時間短縮の再現と展開時間の計測上の増加は[固定経路の評価](../../UnLhaRe/experiments/khc/token-routes/RESULT_20261005.md)へ記録する。これは実装最適化であり、新しい圧縮原理や7-Zip優位を示すものではない。

開発版LHCのMDL前段は、最大257symbolの次回使用順をu16固定配列で保持する。各runで変わるのはheadの次回位置だけなので、先頭検査・二分探索のrank・headの移動から旧rank/run文法と同じイベントを作る。追加scratch514B、形式/CDF/decoderは不変。凍結旧版との同frame・相互復号と測定範囲は[前段の検証](../../UnLhaRe/experiments/khc/ordered-front/RESULT_20261005.md)へ記録する。

