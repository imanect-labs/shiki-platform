---
name: dev-workflow
description: shiki-platform の開発タスクの進め方（ブランチ作成 → issue 化 → 実装 → PR 作成 → issue クローズ）。タスクに着手するとき、PR を作るとき、roadmap のフェーズタスクを実装するときに使う。
---

# 開発フロー

shiki-platform の開発タスクを進める標準手順。docs/roadmap.md の各タスク = 1 GitHub Issue が原則。

## 1. 着手前

- **最初に依頼文を見る。** ブランチ名も Issue も公開されるので、それより先に済ませる。
  依頼文（Issue・human の指示）に、1 社だけの形・分類・言葉が無いかを、`architecture-invariants` スキルの
  「特定の顧客に寄せない」の 4 つで見る。依頼文が「そう作って」と頼んでいても、「業種に寄せない」と書いてあっても見る。
  - あったら、寄っている点、一般化した案、そのとき依頼者が失うものを計画に書く。
  - 一般化しても依頼の目的が果たせるなら、計画でそれを示したうえで、その案で進める。果たせないなら、作る前に human に聞く。
  - ブランチ名と Issue には、一般化した言葉だけを使う。
- **作業は develop から切り、PR も develop 宛てに出す。** 手元のブランチは古いことがあるので、必ず最新化してから切る
  （main や develop で直接作業しない）。

  ```bash
  git fetch origin develop
  git switch -c <branch-name> origin/develop   # 作業中のブランチは git rebase origin/develop
  ```

  - **develop に入れる:** レビューと検品が済み、PR の軽い検査（`ci-ok`）が通ったら、すぐ入れる（squash）。
    最新の develop の取り込みは要らない（衝突したときだけ取り込む）。
  - **main に入れる:** 1日2回、develop を最新の main に重ねた PR（`factory/release-*`）で全量の CI を回し、通ったら
    merge commit で入れる。squash にしない（履歴が離れて、次のまとめが衝突する）。
  - **落ちたとき:** 原因の PR を直すか取り消すまで、main には入れない。直す PR も develop 宛てに出す。
  - preview と本番に載るのは main だけ。develop に入っただけの変更は、まだ載っていない。
  - main が壊れていてすぐ直すものだけは、main から切って main 宛てに出す（省かない CI が回る）。
  - 入れ先は、まず依頼の指示（ファクトリーの指示文など）に書いてあるものに従う。指示に `main` とあれば、`develop` があっても
    main から切って main 宛てに出す（`develop` を `main` と読み替える）。
  - 指示が無く、`develop` も無いとき（`git ls-remote --heads origin develop` が空）も、`main` と読み替える。

  ブランチ名はタスク内容が分かる名前にする。
- human から issue URL が指定されていない場合は、着手前にタスク内容を Issue 化する。
  - ラベル: 領域に応じた area:*（auth / storage / rag / chat / sandbox / agent / gateway / data / web / obs など）。
  - Issue も公開される。作成・更新の前に、題と本文を `python3 scripts/check-private-terms.py text --title "<題>" <本文のファイル>`
    で調べる（手順は `pr` スキルの Phase 5 と同じ）。
- どのフェーズ・どの依存に属するタスクか docs/roadmap.md で確認する（依存: 認証→ストレージ→RAG→チャット→サンドボックス→…）。

## 2. 実装中

- 縦スライス（API → サービス → ストレージ → フロント）で動く状態を保つ。
- architecture-invariants スキルの不変条件を守る（単一チョークポイント / AuthContext / 二段authz / トレイト境界 / codegen）。
- コミットは意味のある単位で、メッセージは日本語・命令形で簡潔に（例: feat(storage): フォルダ共有のReBACタプル付与を追加）。

## 3. 完了時

- 変更したレイヤの検証コマンドを実際に流して通す。CI の正は .github/workflows/ci.yml、
  ローカルでの回し方は /pr の references/gates.md。ゲートのコマンド一覧をここに重複させない（陳腐化するため）。
- PR は /pr スキルで作る。ローカル品質ゲート（CI と同一）・動作確認・パフォーマンス評価・
  ドキュメント整合・独立レビュー・bot レビュー解消までを一通り回す手順がそこにある。
- PR 本文には目的・対応 Issue（Closes #<n>）・検証方法を書く。
- 対応する Issue に close コメントを付けてクローズする（PR 説明に Closes #<n> を含める）。コメントも公開されるので、
  先に `python3 scripts/check-private-terms.py text <コメントのファイル>` で調べる。

## 注意

- 判断に迷ったら必ず human に相談する。特に OpenFGA の relation schema（ポリシ決定）・優先順位・トレイト境界は人が握る領域。
- PR は human が明示的に依頼した場合に作成する。勝手に外部へ公開する操作は確認を取る。
