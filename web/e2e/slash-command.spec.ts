import { test, expect } from "@playwright/test";

import { revealInScrollContainer } from "../src/lib/reveal-in-scroll-container";

import { loginViaKeycloak, uniqueName } from "./helpers";

/// コンポーザのスラッシュコマンド（issue #387）の E2E。
///
/// 候補は `GET /skills/catalog`（モデルが `skill` ツールで見ているカタログと同一の源）由来で、
/// コマンド宣言（`SkillBody.command`）つきは `/<コマンド>`、無いもの（画面で作ったスキル）は
/// スキル名で並ぶ。ここでは宣言つきスキルを
/// 1 つ作り、補完 → 確定（ピル）→ 解除 → 「+」メニューからの打ち込みまでを通す。
/// `SHOTS_DIR` を渡すと各状態の PNG を保存する。
const SHOTS = process.env.SHOTS_DIR;

test.use({ deviceScaleFactor: 2, locale: "ja-JP", viewport: { width: 1280, height: 900 } });

test("スラッシュコマンドの補完と確定", async ({ page }) => {
  await loginViaKeycloak(page);

  // コマンド宣言つきの skill を作る（宣言の編集欄は UI に無い＝バンドル/API が正の経路）。
  const name = uniqueName("research");
  // **コマンド名も一意にする**。別スキルが同じコマンド名を宣言でき（名前空間は強制しない）、
  // 過去実行が残す skill と混ざると候補数が増えて検証が不安定になる。
  const cmd = name.toLowerCase().replace(/[^a-z0-9-]/g, "-");
  await page.goto("/");
  // BFF は同一オリジンからの fetch を要求するため、ページ内で叩く。
  const created = await page.evaluate(async ({ skillName, cmdName }) => {
    // double-submit CSRF（`lib/api.ts` の apiFetch と同じ作法）。
    const csrf = document.cookie.match(/(?:^|;\s*)shiki_csrf=([^;]+)/);
    const res = await fetch("/api/skills", {
      method: "POST",
      credentials: "include",
      headers: {
        "Content-Type": "application/json",
        ...(csrf ? { "X-CSRF-Token": decodeURIComponent(csrf[1]) } : {}),
      },
      body: JSON.stringify({
        name: skillName,
        body: {
          description: "web と社内文書を横断して深掘り調査し、出典つきレポートを書く。",
          instructions: "# 深掘り調査\n手順に従って調査する。",
          command: {
            name: cmdName,
            hint: "調べたいことを入力",
            variants: [
              { args: "", summary: "質問→計画→実行（推奨）" },
              { args: "auto", summary: "質問と計画確認を省略して即実行" },
            ],
          },
        },
      }),
    });
    return { status: res.status, text: await res.text() };
  }, { skillName: name, cmdName: cmd });
  expect(created.status, `skill 作成: ${created.status} ${created.text}`).toBeLessThan(300);
  const skillId = (JSON.parse(created.text) as { id: string }).id;

  await page.reload();
  const input = page.getByLabel("メッセージを入力");

  // `/` を打つと補完が出る。
  await input.fill(`/${cmd}`);
  const menu = page.getByTestId("slash-command-menu");
  await expect(menu).toBeVisible({ timeout: 10_000 });
  await expect(page.getByTestId("slash-command-option")).toHaveCount(2);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/slash-command-menu.png` });

  // マウスを押しただけでは確定しない。候補の外側に移動して離すと取り消せる。
  const firstOption = page.getByTestId("slash-command-option").first();
  const firstBox = await firstOption.boundingBox();
  const inputBox = await input.boundingBox();
  if (!firstBox || !inputBox) throw new Error("補完候補または入力欄の位置が取得できません");
  await page.mouse.move(firstBox.x + firstBox.width / 2, firstBox.y + firstBox.height / 2);
  await page.mouse.down();
  await expect(page.getByTestId("slash-command-pill")).toHaveCount(0);
  await page.mouse.move(inputBox.x + inputBox.width / 2, inputBox.y + inputBox.height / 2);
  await page.mouse.up();
  await expect(page.getByTestId("slash-command-pill")).toHaveCount(0);
  await expect(menu).toBeVisible();
  await expect(input).toBeFocused();

  // Enter で確定するとピルになる。
  await input.press("Enter");
  const pill = page.getByTestId("slash-command-pill");
  await expect(pill).toBeVisible();
  await expect(pill).toContainText(`/${cmd}`);
  await expect(input).toHaveText("");
  // hint がプレースホルダになる。
  await expect(input).toHaveAttribute("placeholder", "調べたいことを入力");
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/slash-command-pill.png` });

  // キャレット先頭の Backspace で外れる。
  await input.press("Backspace");
  await expect(pill).toHaveCount(0);

  // 同じ候補の上で押して離す通常クリックは確定する。
  await input.fill(`/${cmd}`);
  await firstOption.click();
  await expect(pill).toBeVisible();
  await input.press("Backspace");
  await expect(pill).toHaveCount(0);

  // 「+」メニューからも打ち込める。**どのスキルが上位に来るかは順序依存**（メニューは
  // 件数を絞る・#390）なので、特定のコマンドではなく「先頭の項目を選ぶとピルになる」ことを見る。
  await page.getByRole("button", { name: "追加メニューを開く" }).click();
  const menuItem = page.getByTestId("composer-skill-command").first();
  await expect(menuItem).toBeVisible();
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/slash-command-plus-menu.png` });
  // 項目の 1 行目（`/<token>`、宣言の無いスキルはスキル名）がそのままピルになる。
  const token = ((await menuItem.locator("span.block").first().textContent()) ?? "").trim();
  expect(token.length).toBeGreaterThan(0);
  await menuItem.click();
  const pillFromMenu = page.getByTestId("slash-command-pill");
  await expect(pillFromMenu).toBeVisible();
  await expect(pillFromMenu).toContainText(token);
  // 「最近使ったスキル」はユーザー＋テナント単位のキーに記録される（素のキーには書かない・#817）。
  const recentKeys = await page.evaluate(() =>
    Object.keys(window.localStorage).filter((k) => k.startsWith("shiki.composer.recent-skills")),
  );
  expect(recentKeys).toHaveLength(1);
  expect(recentKeys[0]).toMatch(/^shiki\.composer\.recent-skills@[^|]+\|.+$/);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/slash-command-pill-auto.png` });

  // 補完で確定しなくても、直接打ち切ったコマンドは**送信時に解決される**（#387・Codex P2）。
  // 候補が閉じることだけでなく、POST に対象 skill が載ることまで見る（skills を落とす回帰を防ぐ）。
  // 語そのものを押すと外れる（#768。本文の先頭に入る語になった）。
  await pillFromMenu.click();
  const posted = page.waitForRequest(
    (r) => r.method() === "POST" && /\/api\/threads\/[^/]+\/messages$/.test(r.url()),
  );
  // 既知のコマンドに続けた本文が説明文の語でも、補完は開かない（Enter が送信になる）。
  await input.fill(`/${cmd} web 社内文書`);
  await expect(page.getByTestId("slash-command-menu")).toHaveCount(0);
  await input.fill(`/${cmd} auto 市場規模を調べて`);
  await expect(page.getByTestId("slash-command-menu")).toHaveCount(0);
  await page.getByRole("button", { name: "送信" }).click();
  const body = JSON.parse((await posted).postData() ?? "{}") as {
    text?: string;
    skills?: { artifact_id: string }[];
    autonomous?: boolean;
  };
  expect(body.skills?.length, `skills が載っていない: ${JSON.stringify(body)}`).toBe(1);
  expect(body.skills?.[0].artifact_id).toBe(skillId);
  // コマンドはリテラルとして本文の先頭に残る（意味づけは skill の instructions が持つ）。
  expect(body.text).toBe(`/${cmd} auto 市場規模を調べて`);
  // コマンド起動は長ホライズン（通常チャットの max_steps=6 では多段の作法が切れる）。
  expect(body.autonomous).toBe(true);
});

test("コマンド宣言の無い自作スキルも / と「スキルを検索」から呼べる", async ({ page }) => {
  await loginViaKeycloak(page);

  // 画面で作るスキルと同じく command を持たない（`/` 名は作られず、スキル名で探す）。
  const uniq = uniqueName("mine");
  const name = `週報 ${uniq}`;
  await page.goto("/");
  const created = await page.evaluate(async (skillName) => {
    const csrf = document.cookie.match(/(?:^|;\s*)shiki_csrf=([^;]+)/);
    const res = await fetch("/api/skills", {
      method: "POST",
      credentials: "include",
      headers: {
        "Content-Type": "application/json",
        ...(csrf ? { "X-CSRF-Token": decodeURIComponent(csrf[1]) } : {}),
      },
      body: JSON.stringify({
        name: skillName,
        body: { description: "週報を定型で書く自作スキル。", instructions: "# 週報\n定型で書く。" },
      }),
    });
    return { status: res.status, text: await res.text() };
  }, name);
  expect(created.status, `skill 作成: ${created.status} ${created.text}`).toBeLessThan(300);
  const skillId = (JSON.parse(created.text) as { id: string }).id;

  await page.reload();
  const input = page.getByLabel("メッセージを入力");

  // `/` の後に打った語をスキル名で探して出す（`/` 付きのコマンド名にはしない）。
  await input.fill(`/${uniq}`);
  const option = page.getByTestId("slash-command-option");
  await expect(option).toHaveCount(1, { timeout: 10_000 });
  await expect(option).toContainText(name);
  await expect(option).not.toContainText(`/${uniq}`);
  await input.fill("");

  // 「+」の「スキルを検索」は入力欄の先頭に `/` を入れて補完を開く。書きかけの本文は残り、
  // Esc でやめると入れた `/` 行だけが外れる。
  await input.fill("今週分をまとめて");
  await page.getByRole("button", { name: "追加メニューを開く" }).click();
  await page.getByTestId("composer-search-skills").click();
  await expect(page.getByTestId("slash-command-menu")).toBeVisible();
  // フォーカスは「+」メニューが閉じきってから入力欄へ移る。移る前のキーは入力欄に届かない。
  await expect(input).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("slash-command-menu")).toHaveCount(0);
  await expect(input).toHaveText("今週分をまとめて");
  await page.getByRole("button", { name: "追加メニューを開く" }).click();
  await page.getByTestId("composer-search-skills").click();
  await expect(page.getByTestId("slash-command-menu")).toBeVisible();
  await expect(input).toBeFocused();
  await expect(input).toContainText("今週分をまとめて");
  await page.keyboard.type(uniq);
  await expect(option).toHaveCount(1);
  if (SHOTS) await page.screenshot({ path: `${SHOTS}/skill-search-slash.png` });
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("slash-command-pill")).toContainText(name);
  await expect(input).toHaveText("今週分をまとめて");

  // 送ると、この発話にだけその skill がピンされる。本文にコマンドのリテラルは付けない。
  const posted = page.waitForRequest(
    (r) => r.method() === "POST" && /\/api\/threads\/[^/]+\/messages$/.test(r.url()),
  );
  await page.getByRole("button", { name: "送信" }).click();
  const body = JSON.parse((await posted).postData() ?? "{}") as {
    text?: string;
    skills?: { artifact_id: string }[];
  };
  expect(body.skills?.[0]?.artifact_id).toBe(skillId);
  expect(body.text).toBe("今週分をまとめて");
});

/// 一覧は入力欄の枠の中にあり、枠の外の要素とは z-index の数字だけでは前後が決まらない。見えているかではなく、
/// 重なった点でいちばん手前にある要素を確かめる（toBeVisible は、文字が上に重なっていても通る）。
test("ホームの補完の一覧は、モードの切り替えより手前に出る", async ({ page }) => {
  await loginViaKeycloak(page);
  let count = 1;
  await page.route("**/api/skills/catalog*", (route) =>
    route.fulfill({
      json: {
        skills: Array.from({ length: count }, (_, i) => ({
          id: `00000000-0000-4000-8000-${String(i + 1).padStart(12, "0")}`,
          version: 1,
          name: `見本のスキル ${i + 1}`,
          description: "一覧の重なりを確かめるための見本。",
          command: null,
        })),
        builtin_commands: [],
      },
    }),
  );

  for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    // 1 件と、高さの上限を超えて一覧の中がスクロールする件数。
    for (count of [1, 20]) {
      await page.goto("/");
      await page.getByLabel("メッセージを入力").fill("/");
      await expect(page.getByTestId("slash-command-option")).toHaveCount(count, { timeout: 10_000 });

      const seen = () =>
        page.evaluate(() => {
          const menu = document.querySelector('[data-testid="slash-command-menu"]')!;
          const box = menu.getBoundingClientRect();
          let overlapped = 0;
          const inFront: string[] = [];
          for (const el of document.querySelectorAll('[role="tab"][data-testid^="home-mode-"] > :is(span, svg)')) {
            const r = el.getBoundingClientRect();
            const x = r.left + r.width / 2;
            const y = r.top + r.height / 2;
            if (r.width === 0 || x <= box.left || x >= box.right || y <= box.top || y >= box.bottom) continue;
            overlapped += 1;
            const top = document.elementFromPoint(x, y);
            if (!menu.contains(top)) inFront.push(el.closest("button")!.dataset.testid!);
          }
          return { overlaps: overlapped >= 3, inFront };
        });
      // overlaps は、重なる配置のまま確かめていることの裏取り（重ならなくなったら、この E2E は何も見ていない）。
      // 画面に入ってくる動きが落ち着くまで待つ。
      await expect
        .poll(seen, { message: `幅 ${viewport.width}・候補 ${count} 件` })
        .toEqual({ overlaps: true, inFront: [] });
    }
  }
});

test("候補の表示位置を合わせても一覧の祖先はスクロールしない", async ({ page }) => {
  await page.setContent(`
    <div id="outer" style="height:100px;overflow:auto">
      <div style="height:75px"></div>
      <div id="list" style="height:80px;overflow:auto;border:2px solid">
        <div style="height:90px"></div>
        <div id="option" style="height:20px;scroll-margin-top:12px">候補</div>
        <div style="height:90px"></div>
      </div>
    </div>
  `);
  const geometry = () => page.evaluate(() => ({
    outer: document.querySelector("#outer")!.scrollTop,
    list: document.querySelector("#list")!.scrollTop,
    page: window.scrollY,
  }));
  // 負の対照: 以前の scrollIntoView は、同じ座標条件で一覧の外側まで動かす。
  await page.evaluate(() => document.querySelector("#option")!.scrollIntoView({ block: "nearest" }));
  expect((await geometry()).outer).toBeGreaterThan(0);
  await page.evaluate(() => {
    document.querySelector("#outer")!.scrollTop = 0;
    document.querySelector("#list")!.scrollTop = 0;
  });

  await page.evaluate((source) => {
    const reveal = (0, eval)(`(${source})`) as typeof revealInScrollContainer;
    reveal(document.querySelector<HTMLElement>("#list")!, document.querySelector<HTMLElement>("#option")!);
  }, revealInScrollContainer.toString());
  expect(await geometry()).toEqual({ outer: 0, list: 30, page: 0 });

  await page.evaluate((source) => {
    const list = document.querySelector<HTMLElement>("#list")!;
    list.scrollTop = 120;
    const reveal = (0, eval)(`(${source})`) as typeof revealInScrollContainer;
    reveal(list, document.querySelector<HTMLElement>("#option")!);
  }, revealInScrollContainer.toString());
  expect(await geometry()).toEqual({ outer: 0, list: 78, page: 0 });
});
