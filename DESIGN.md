# UnLhaRe の実装設計

## 目的と境界

このリポジトリは、実装も試験入口も独立した2つのLHAライブラリを持つ。

- **近代化版 `UnLhaRe/`**: Rust 1.101.0 / edition 2024。Windows x64/ARM64とmacOS ARM64を対象とし、旧x86 ABIを引き継がない。Rust API・UTF-8 C ABI・.NET（NuGet `Kagayoi.UnLhaRe`）・CLIを提供する。利用手順と機能境界は [新版README](UnLhaRe/README.md)。
- **互換版 `UnLha32Re/`**: UNLHA32.DLL 3.00.0.5 の x86 ABI と観測可能な動作を再現する Windows DLL `UNLHA32RE.DLL`。完全互換は目標であり、全入力・全副作用の一致を示すものではない。確認範囲・既知の差異・データ保護上の例外は [プロジェクト README](UnLha32Re/README.md) が正本。

元のx86ソースやDLLを近代化版へリンクしない。

## 近代化版

`src/lib.rs`（公開API・Limits）、`reader.rs`（delharcによる読取・CRC検査・no-replace公開）、`writer.rs`（oxiarc-lzhufによる作成）、`directory.rs`（リンク非追跡の走査）、`ffi.rs` / `ffi/app.rs`（C ABI 1とAPI level 2〜6）、`bindings/dotnet/` が主な部品。操作ごとに状態を所有し、既存出力を置換せず、CRC一致後にだけ公開する。進捗・キャンセル・Limitsは呼び出し単位で受け取り、特定のアプリやUIへ依存しない。配信は main の版タグ `unlhare-v<版>` のpushで署名し、Cloudflare R2 へ送る。部品表・API levelごとの契約・配信は [構成とAPI契約](docs/design/modern-api-contracts.md)。

独自高圧縮形式LHCは `src/lhc/` にLHAの経路と独立して統合し、製品からexperimentsへのpath依存を持たない。既定はrevision 1（MDL）で、他のrevisionは明示指定の開発用候補であり、7-Zip比の総合目標は未達。

- [並列展開・作成パイプライン](docs/design/lhc-parallel-pipeline.md): worker数に依存しない書庫byteと、書庫順のCRC・公開。
- [実験用 archive revision](docs/design/lhc-experimental-revisions.md): revision 2〜19の候補（LZ、KRS、G32、Delta16、PPMII、長距離LZ）とメモリ例外。
  - [ブロック単位試行 revision](docs/design/lhc-block-trial-revisions.md): revision 2〜8のblock単位候補試行。
  - [PPMIIテキスト候補](docs/design/lhc-portfolio-ppm.md): revision 11の`LPM1BLK`。
  - [長距離LZ](docs/design/lhc-long-range-lz.md): revision 12〜19の`LLZ1BLK`（18は行の中の位置の文脈を使うmethod 4、19は縮まない塊の無圧縮格納）と大きなentryのメモリ例外。
    - [literal混合と16bit確率](docs/design/lhc-literal-mixing.md): revision 15・16のliteral予測とmethodの選択。
    - [128MiB窓](docs/design/lhc-far-window.md): revision 17の参照距離の拡大と作成のメモリ計画。
- [KCS1空間符号化encoder](docs/design/lhc-spatial-encoder.md): 有界Count/Literal記録とメモリ課金。
- [MDLの実装最適化](docs/design/lhc-mdl-optimizations.md): 形式を変えない表・decoderの最適化。
- [研究用ツールと探索近似](docs/design/lhc-research-tools.md): 製品APIに影響しない計測・solid group・BT4/beam。

## 互換版

| 場所 | 責務 |
| --- | --- |
| `UnLha32Re/include/`、`src/unlhare.def` | 公開構造体・定数・宣言、エクスポート名と序数、SFX フッター形式 |
| `UnLha32Re/src/unlhare.cpp` | A/W API、コマンド解釈、書庫ハンドルと検索、メモリ操作、文字コード変換、エラー・共有状態、設定と Windows ファイル操作 |
| `UnLha32Re/third_party/lha/src/` | Windows/DLL 対応と互換修正を含む LHa 系のヘッダー読み書き、圧縮・復号 |
| `UnLha32Re/src/lha_progress.c` | C エンジンから DLL 側への進捗・中断の橋渡し |
| `UnLha32Re/src/unlhare.rc`、`sfx/` | DLL リソースと設定画面、自己解凍ローダー |
| `UnLha32Re/tests/`、`scripts/` | API 観測プローブ、原版との差分比較、fixture 生成、ビルドと試験の実行・分離 |

呼び出し・書庫ハンドルの検索状態・共有状態・各コマンドの確認と失敗時の保持は [データフローと状態](docs/design/compat-data-flow.md)、ビルド・試験プロファイル・リリース検証・DWM監視は [ビルドと検証](docs/design/compat-build-verification.md) を参照する。

### 不変条件と採用済みの判断

- **バイナリ互換を優先する。** x86、stdcall、1 バイト境界の公開構造体、原版の名前・序数とバージョンリソースを維持する。これにより既存ホストとの接続を保つ一方、型幅や API 形状の自由な変更には制約がある。
- **既存 LHa 系コードを組み込む。** UnLha64x 由来のラッパーと LHa エンジンを拡張している。原版 DLL は比較対象であり製品のリンク先ではない。既存コードを活用する代わりに派生元の配布条件を引き継ぐ。詳細は [第三者告知](UnLha32Re/THIRD_PARTY_NOTICES.md) に集約する。
- **データ保護を互換性より優先する条件がある。** 未格納入力や拒否された既存項目の保持、破損しない LH3 出力などは意図的な差異であり、原版との単純一致ではなく保持・復元の試験で保証する。例外の一覧はプロジェクト README を参照する。
- **API ごとのエラー契約を維持する。** メモリ展開はデータ CRC 不一致を必ずしもエラーにしないため、その成功だけでは整合性を保証できない。CRC 検査は `UnlhaCheckArchive` の契約で別途扱う。
- **組み込みエンジンはホストのシグナル処理を変更しない。** `LHA_LIBRARY` ビルドでは CLI 用の SIGINT/SIGHUP ハンドラー登録・無視を除外し、中断は DLL の通知経路で扱う。ホストプロセス全体に及ぶ副作用を避けるための境界である。
- **不正な復号表を使用前に拒否する。** Huffman 表の符号長・反復数・木の添字を検査し、表の充足度は桁あふれしない幅で判定する。不正入力を通常のエラー経路へ戻すことで、配列外参照を防ぐ。符号長がすべて 0 の表だけは、原版が受理する書庫（LH3 の単一群ブロック、LX1・lh5 系の位置木）を読むための互換例外として受理し、全エントリを記号 0 に固定する。
- **SFX は展開エンジンを内包する。** ローダー、書庫、DLL と位置・サイズを持つフッターを使い、実行時にフッターの範囲を検査して DLL を一時ファイルへ取り出す。`UnlhaW` で自身の書庫を展開後、DLL を解放して一時ファイルを削除する。外部 DLL の配置に依存しない代わりに一時ファイルの作成・ロードが必要となる。
- **試験の表示と設定を隔離する。** `DesktopRunner` と互換試験プログラムは非表示デスクトップを使い、分離失敗時は停止する。ダイアログを含む実動作を検証できる一方、これはファイルやネットワークを制限するサンドボックスではない。
