// 配る形のアプリとインストーラーを作る。CI と手元で同じものを使う。
//
//   node installer/build.mjs [tauri build の引数…]
//
// `npx tauri build` との違いは 2 つ: 第三者ライセンスの一覧を作って同梱することと、ビルドした PC のパス（利用者の
// 名前を含む）が実行ファイルに残らないように置き換えること。e2e フィーチャは入れない。
import { spawnSync } from 'node:child_process';
import { homedir } from 'node:os';
import path from 'node:path';

import { DESKTOP, tauri } from './config.mjs';
import { write } from './licenses.mjs';

// 後に書いた置き換えが勝つので、広いものから並べる。
const remap = [
  [homedir(), '/builder'],
  [process.env.CARGO_HOME || path.join(homedir(), '.cargo'), '/cargo'],
  [path.dirname(DESKTOP), '/src'],
].map(([from, to]) => `--remap-path-prefix=${from}=${to}`);
const given =
  process.env.CARGO_ENCODED_RUSTFLAGS?.split('\x1f') ??
  process.env.RUSTFLAGS?.split(/\s+/).filter(Boolean) ??
  [];

const args = process.argv.slice(2);
write(args.includes('--target') ? args[args.indexOf('--target') + 1] : undefined);

const { command, args: full } = tauri([
  'build',
  '--ci',
  '--config',
  'app/tauri.dist.conf.json',
  ...args,
  '--',
  '--locked',
]);
const result = spawnSync(command, full, {
  cwd: DESKTOP,
  stdio: 'inherit',
  env: { ...process.env, CARGO_ENCODED_RUSTFLAGS: [...given, ...remap].join('\x1f') },
});
process.exit(result.status ?? 1);
