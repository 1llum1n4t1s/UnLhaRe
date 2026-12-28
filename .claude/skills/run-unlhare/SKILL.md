---
name: run-unlhare
description: UnLhaRe（64bit版・Rust、CLI とライブラリ）をビルドして動作確認する。起動・実行・ビルド・テスト・スモーク確認・LHA/LHC の圧縮と展開を求められたときに使う。
---

LHA / LHC アーカイバの Rust ライブラリと CLI（画面なし）。`smoke.ps1` が `unlhare-cli` をビルドして実際に圧縮・展開する。対象は `UnLhaRe/`。コマンドはリポジトリ直下の PowerShell で実行する。

## 前提

Rust（版は `UnLhaRe/rust-toolchain.toml`）と MSVC ビルドツール、PowerShell 7。

## 実行（エージェント用）

```powershell
pwsh -NoProfile -File .claude/skills/run-unlhare/smoke.ps1
```

`%TEMP%` の使い捨てフォルダーで、`create` / `lhc-create` → `test` → `list` → `extract` を行い、SHA-256 で一致を照合する。`OK  lzh`、`OK  lhc`、`PASS`（終了コード0）なら成功。出力先は `UnLhaRe/build/cargo`。

個別に使う CLI は `UnLhaRe/build/cargo/release/unlhare-cli.exe`（`--help` で一覧）。

## テスト

`UnLhaRe/` で実行する。

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'build\cargo'
cargo test --locked --test roundtrip
```

5件成功。fmt・clippy・全テスト・bundle 作成は `scripts/build.ps1 -Test`（`UnLhaRe/AGENTS.md`）。`experiments/khc` の実験は別の入口を使う（ルート `AGENTS.md` の Lessons）。

## 対象外

`UnLha32Re/`（x86 互換版）は、利用者がその版を明示したときだけルート `AGENTS.md` の手順で扱う。
