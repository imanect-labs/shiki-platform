// 配る物の名前と版を、正本（tauri.conf.json と Cargo.toml）から読む。
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const DESKTOP = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
export const TAURI_CLI = '@tauri-apps/cli@2.13.1';

export const config = JSON.parse(readFileSync(path.join(DESKTOP, 'app', 'tauri.conf.json'), 'utf8'));

export const version = /^\[workspace\.package\][^[]*?^version = "([^"]+)"/m.exec(
  readFileSync(path.join(DESKTOP, 'Cargo.toml'), 'utf8'),
)[1];

/** npx で Tauri の CLI を呼ぶ形。Windows の npx は .cmd なので cmd を通す。引数に空白を入れない。 */
export function tauri(args, platform = process.platform) {
  const npx = ['npx', '--yes', TAURI_CLI, ...args];
  return platform === 'win32'
    ? { command: 'cmd', args: ['/d', '/c', ...npx] }
    : { command: npx[0], args: npx.slice(1) };
}
