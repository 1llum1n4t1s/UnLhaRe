# LHC の長距離 LZ（revision 12〜18）

開発版LHCの明示的な`LongRangeTrial` / CLI `long-range-trial`はarchive revision 12を作る。8MiB以上のentryだけを`src/lhc/longlz/`の長距離LZ（frame `LLZ1BLK`）で格納し、それ以外は`PortfolioPpmTrial`と同じ候補を使う。symbolはLZMA系（lc3 lp0 pb2、range coder 11bit確率）で、block（1MiB）ごとにmodelを初期化し、2 blockを1つのwaveとして、各blockは自分のblockとwave開始より前の同じentryの過去64MiB未満だけを参照する。同じwaveの2 blockは並列に復号でき、`pipeline.rs`は履歴を1MiB blockの共有列（`Segment`）で持ち、wave前のblockの消費後にLLZ1BLKを投入する（同時に動くのは最大2 worker）。逐次の展開は同じ規則で履歴をblock列に保つ。`decompress_block`はLLZ1BLKを単独では復号しない。作成は`par.rs`で、4byte hashを256区分に分けて領域ごとに位置数が均等になるようthreadへ割り当て、探索単位（1MiB）ごとの前処理（2/3byte hashの更新と分担位置の振り分け）は1threadが次の単位の探索と並行して行い、各threadは分担の位置だけ二分木（BT4）を組み替える。同じ木の探索は位置順を保ち、異なる木の探索を1threadで最大8本交互に進めてmemory待ちを重ねる。一致の結果はデータ・窓長・cutだけで決まるため、worker数で書庫のbyteは変わらない。同じ種類のbyteが続くrunの内側は木へ入れず、距離1の一致だけを出す。作成は1160MiBのcodec memory（木520MiB、hash先頭64MiB、一致置き場最大512MiB、索引32MiB、探索単位の前処理32MiB）とentry全体のbufferを使い、64MiBのcodec予算を超える。これは2026-11-14に本人が大きなentryに限って許可した例外で、`max_codec_memory_bytes`が足りなければ処理前に拒否する。512MiBを超えるentryは従来のblockで格納する。展開はenwik8で約73MiB。

revision 13（`LongRangeNearTrial`）は同じ構造のまま、通常一致の距離を更新前のrep距離との差（65536以内）で書く近傍符号をLLZ1BLK frame revision 2として加え、archive revisionとframe revisionを1対1に対応させる（取り違えは拒否）。符号化は`longlz/codec.rs`の`near_code`（emit）と`dist_costs`（parseの距離価格）、復号は`decode_segment`の const generic（`NEAR`）で単相化する。

revision 14（`LongRangeWideTrial`）は`longlz::Layout`（frame revision・segment長・近傍の有無）をarchive revisionから引き、segmentを4MiBにする。archiveのblockは1MiBのままで、LLZ1BLKのentryでは1 frameが1 segmentを覆うため、一覧・逐次展開・並列展開の事前走査とProducerは`UnitReader`で単位を決める（最初のframeのfamilyでentryの単位が決まる）。作成は`par.rs`の`Plan`で、一致探索の同期単位1MiB、同時parse最大`min(threads,4)` segment、一致置き場は(thread, slot)ごとの640KiB（128Ki件×5B）chunk列で640MiBを上限とし、上限に近づくと完成済みsegmentを先にparseする。frameはsinkへ順に渡す。出力はthread数と解放の時機に依存しない。

契約は`UnLhaRe/tests/lhc_long_e2e.rs`と`src/lhc/longlz/mod.rs`の単体試験、試作（`UnLhaRe/examples/longlz*`）の出力とのblock単位の一致確認、仕様は[形式仕様](../../UnLhaRe/LHC_FORMAT.md#archive-revision-12大きなentryを長距離lzで格納実験候補)。

revision 15（`LongRangeMixTrial`）と16（`LongRangeFineTrial`）は、literalの混合予測と16bit確率をframeのmethodとして加え、作成時に縮む方式を選ぶ。方式・選択条件・未見集合での不合格判定は[literal混合と16bit確率](lhc-literal-mixing.md)。

revision 17（`LongRangeFarTrial`）は窓を128MiBへ広げ、entry長から符号化の窓と一致置き場を決めて作成memoryを2032MiB以内に収める。memory計画・既知の欠点・実測は[128MiB窓](lhc-far-window.md)。

revision 18（`LongRangeLineTrial`）は窓・配置・method 0〜3 をrevision 17のまま、frame revision 7のmethod 4を加える。method 4は、制御記号（is_match・is_rep・g0〜g2・rep0_long・near_flag・len・rep_len・距離slot）の確率を「segment内の直前のLFより後の空白の数（15で止める）×直前byteの種類（5区分）」の80文脈ごとに持つ。作成は1回のparseで method 4 の body も書き、revision 17の規則で選んだframeの実効長より0.3%以上縮むframeだけを method 4 にする（どのframeもrevision 17より大きくならない）。復号は、行の位置の更新を16 byte単位の分岐なしの処理（SSE2または128bit整数）で行い、制御記号の確率を(文脈, state)ごとに32 byteの1組に並べる。hdfsの展開はrevision 17比+14.6%（4 thread）で、利用者が+10%に届かないことを承知のうえで採用した。ARM64はネイティブの試験がCIで通っているが、速度は未測定。符号の詳細は[形式仕様](../../UnLhaRe/LHC_FORMAT.md#archive-revision-18行の中の位置の文脈を制御記号に加えた長距離lz実験候補)、実測は`UnLhaRe/experiments/khc/REVISION18_20261218.md`。
