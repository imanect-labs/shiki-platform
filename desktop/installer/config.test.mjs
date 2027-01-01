// インストーラーの設定どうしが食い違っていないかを確かめる。
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';

import { config, DESKTOP, version } from './config.mjs';

const read = (...parts) => readFileSync(path.join(DESKTOP, ...parts), 'utf8');

test('MSI の upgrade code は変えない（変えると、古い版を置き換えずに 2 つ入る）', () => {
  assert.equal(config.bundle.windows.wix.upgradeCode, '5ad6d8e1-0cca-4036-862f-a17d3bb9e0ac');
  assert.equal(config.bundle.windows.allowDowngrades, false);
});

test('MSI の版にできる形で、版を付けている', () => {
  assert.match(version, /^\d{1,3}\.\d{1,3}\.\d{1,5}$/);
});

test('画面に出す名前とデータの場所が、設定と同じ', () => {
  const wxl = read('installer', 'windows', 'ja-JP.wxl');
  assert.ok(wxl.includes(`${config.productName} を起動する`));
  assert.ok(wxl.includes(config.identifier));
});

test('NSIS に足すファイルは、BOM 付きの UTF-8', () => {
  assert.equal(read('installer', 'windows', 'hooks.nsh').charCodeAt(0), 0xfeff);
});

test('MSI の文の角かっこは、プロパティの参照でなければ [\[] と [\]] で書く（そのまま書くと消える）', () => {
  const wxl = read('installer', 'windows', 'ja-JP.wxl');
  for (const [, text] of wxl.matchAll(/<String [^>]*>([^<]*)<\/String>/g)) {
    for (const [, name] of text.replaceAll(/\[\\.\]/g, '').matchAll(/\[([^\]]*)\]/g)) {
      assert.match(name, /^[A-Za-z_][A-Za-z0-9_.]*$/, text);
    }
  }
});

test('MSI の片付けは、管理者が選べる入れ先のパスを PowerShell のコードに埋め込まない', () => {
  const wxs = read('installer', 'windows', 'uninstall.wxs');
  const [, command] = /Value="(&quot;\[System64Folder\][^"]*)"/.exec(wxs);
  assert.ok(!command.includes('[INSTALLDIR]'), '入れ先に \' があると、壊れるか、別のコードが SYSTEM で動く');
  // handlebars は \{{ を置き換えずに残す。
  assert.ok(!command.includes('\\{{'));
});
