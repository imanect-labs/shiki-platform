import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { after, test } from 'node:test';

import { render } from './licenses.mjs';

const root = mkdtempSync(path.join(tmpdir(), 'shiki-licenses-'));
after(() => rmSync(root, { recursive: true, force: true }));

/** 作り物の cargo metadata。クレートごとに [ライセンス, パッケージに入っている本文, 依存] を書く。 */
function metadata(crates) {
  const packages = Object.entries(crates).map(([name, [license, text]]) => {
    const dir = path.join(root, name);
    mkdirSync(dir, { recursive: true });
    if (text) writeFileSync(path.join(dir, 'LICENSE'), text);
    return { id: name, name, version: '1.0.0', license, manifest_path: path.join(dir, 'Cargo.toml') };
  });
  const nodes = Object.entries(crates).map(([name, [, , deps = []]]) => ({
    id: name,
    deps: deps.map(([pkg, kind = null]) => ({ pkg, dep_kinds: [{ kind }] })),
  }));
  return { packages, resolve: { nodes }, workspace_members: ['shiki-desktop'] };
}

const app = (...deps) => [null, null, deps];

test('アプリに入る依存の本文を並べ、開発用とビルド用は入れない', () => {
  const text = render(
    metadata({
      'shiki-desktop': app(['runtime'], ['testing', 'dev'], ['generator', 'build']),
      runtime: ['MIT', 'Copyright (c) Runtime', [['deep']]],
      deep: ['Apache-2.0', 'Apache の本文'],
      testing: ['MIT', 'テスト用'],
      generator: ['MIT', 'ビルド用'],
    }),
  );
  assert.match(text, /^runtime 1\.0\.0 — MIT — https:\/\/crates\.io\/crates\/runtime\/1\.0\.0$/m);
  assert.match(text, /^deep 1\.0\.0 — Apache-2\.0/m);
  assert.doesNotMatch(text, /testing|generator|shiki-desktop 1/);
});

test('ライセンスの指定が無いクレートがあれば失敗する', () => {
  const broken = metadata({ 'shiki-desktop': app(['nameless']), nameless: [null, '本文はある'] });
  assert.throws(() => render(broken), /nameless 1\.0\.0: ライセンスの指定がありません/);
});

test('本文の無いクレートには、用意した本文を添える', () => {
  const text = render(metadata({ 'shiki-desktop': app(['bare']), bare: ['Zlib OR Apache-2.0 OR MIT', null] }));
  assert.match(text, /対象: bare 1\.0\.0[^\n]*\n=+\n\nCopyright \(c\) the bare authors\n\nMIT License/);
});

test('本文を用意できないライセンスは失敗する', () => {
  for (const license of ['Zlib', 'MIT AND Unicode-3.0']) {
    const broken = metadata({ 'shiki-desktop': app(['odd']), odd: [license, null] });
    assert.throws(() => render(broken), /odd 1\.0\.0: 本文がパッケージに無く/, license);
  }
});

test('NOTICE や COPYRIGHT だけのクレートは、本文があることにしない', () => {
  for (const [file, license] of [['NOTICE', 'Apache-2.0'], ['COPYRIGHT', 'Zlib']]) {
    const name = `only-${file.toLowerCase()}`;
    const data = metadata({ 'shiki-desktop': app([name]), [name]: [license, null] });
    writeFileSync(path.join(root, name, file), '著作権の表示だけ');
    assert.throws(() => render(data), new RegExp(`${name} 1\\.0\\.0: 本文がパッケージに無く`), file);
  }
  const data = metadata({ 'shiki-desktop': app(['noted']), noted: ['MIT', null] });
  writeFileSync(path.join(root, 'noted', 'NOTICE'), 'Noted の表示');
  const text = render(data);
  assert.match(text, /Noted の表示/);
  assert.match(text, /MIT License/);
});
