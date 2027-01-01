// 署名（macOS は公証も）をした配布物を作る。手順と環境変数は docs/desktop/packaging.md。
//
//   node installer/sign.mjs [--skip-build]
//
// 鍵と合言葉は環境変数だけから読み、画面にもログにも出さない。実行ファイルを作る段（依存クレートのコードが動く）
// には渡さない。何も設定が無ければ、何も作らずに終わる。
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { config, DESKTOP, tauri, version } from './config.mjs';

const MAC_API_KEY = ['APPLE_API_KEY', 'APPLE_API_ISSUER', 'APPLE_API_KEY_PATH'];
const MAC_APPLE_ID = ['APPLE_ID', 'APPLE_PASSWORD', 'APPLE_TEAM_ID'];
const MAC_CERTIFICATE = ['APPLE_CERTIFICATE', 'APPLE_CERTIFICATE_PASSWORD'];
const SIGNING = {
  darwin: ['SHIKI_MAC_SIGNING_IDENTITY', ...MAC_CERTIFICATE, ...MAC_API_KEY, ...MAC_APPLE_ID],
  win32: ['SHIKI_WIN_SIGN_COMMAND', 'SHIKI_WIN_CERTIFICATE_THUMBPRINT', 'SHIKI_WIN_TIMESTAMP_URL'],
};
const SECRETS = [...SIGNING.darwin, ...SIGNING.win32, 'APPLE_SIGNING_IDENTITY'];

const DOC = 'docs/desktop/packaging.md';

class SettingError extends Error {}

const without = (env, names) =>
  Object.fromEntries(Object.entries(env).filter(([name]) => !names.includes(name)));

function macSettings(env) {
  if (!env.SHIKI_MAC_SIGNING_IDENTITY) {
    throw new SettingError('SHIKI_MAC_SIGNING_IDENTITY（Developer ID Application の証明書の名前）がありません。');
  }
  const some = (names) => names.some((name) => env[name]);
  const all = (names) => names.every((name) => env[name]);
  if (some(MAC_CERTIFICATE) && !all(MAC_CERTIFICATE)) {
    throw new SettingError(`${MAC_CERTIFICATE.join(' と ')} は、両方を設定してください。`);
  }
  let notary;
  if (all(MAC_API_KEY)) {
    notary = ['--key', env.APPLE_API_KEY_PATH, '--key-id', env.APPLE_API_KEY, '--issuer', env.APPLE_API_ISSUER];
  } else if (all(MAC_APPLE_ID)) {
    notary = ['--apple-id', env.APPLE_ID, '--password', env.APPLE_PASSWORD, '--team-id', env.APPLE_TEAM_ID];
  } else {
    throw new SettingError(
      `公証の設定がそろっていません。${MAC_API_KEY.join('・')} か、${MAC_APPLE_ID.join('・')} を設定してください。`,
    );
  }
  // tauri は、環境変数に API キーと Apple ID の両方があると Apple ID を使う。使う方だけを渡す。
  // APPLE_SIGNING_IDENTITY も渡さない。tauri は、ここで作る設定よりこの環境変数を優先する。
  return { notary, unused: [...(all(MAC_API_KEY) ? MAC_APPLE_ID : MAC_API_KEY), 'APPLE_SIGNING_IDENTITY'] };
}

function windowsSettings(env) {
  const { SHIKI_WIN_SIGN_COMMAND: command, SHIKI_WIN_CERTIFICATE_THUMBPRINT: thumbprint } = env;
  if (Boolean(command) === Boolean(thumbprint)) {
    throw new SettingError(
      'SHIKI_WIN_SIGN_COMMAND（署名サービスのコマンド）と SHIKI_WIN_CERTIFICATE_THUMBPRINT（証明書の拇印）の、どちらか一方を設定してください。',
    );
  }
  if (command) {
    let parts;
    try {
      parts = JSON.parse(command);
    } catch {
      parts = null;
    }
    if (!Array.isArray(parts) || !parts.every((p) => typeof p === 'string') || !parts.includes('%1')) {
      throw new SettingError('SHIKI_WIN_SIGN_COMMAND は、"%1"（署名するファイル）を含む文字列の配列を JSON で書いてください。');
    }
    const [cmd, ...args] = parts;
    return { signCommand: { cmd, args } };
  }
  if (!env.SHIKI_WIN_TIMESTAMP_URL) {
    throw new SettingError('SHIKI_WIN_TIMESTAMP_URL（タイムスタンプのサーバー）がありません。');
  }
  return {
    certificateThumbprint: thumbprint,
    digestAlgorithm: 'sha256',
    timestampUrl: env.SHIKI_WIN_TIMESTAMP_URL,
    tsp: true,
  };
}

/** 署名とタイムスタンプを確かめる PowerShell。1 つでも欠ければ失敗する。 */
export function verifySignatures(files) {
  const list = files.map((file) => `'${file.replaceAll("'", "''")}'`).join(',');
  const script = `$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'
foreach ($f in ${list}) {
  $s = Get-AuthenticodeSignature -LiteralPath $f
  if ($s.Status -ne 'Valid') { throw ('signature is not valid: ' + $f + ' ' + $s.Status) }
  if (-not $s.TimeStamperCertificate) { throw ('no time stamp: ' + $f) }
  Write-Output ('signed: ' + $f)
}`;
  return {
    command: 'powershell',
    args: ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(script, 'utf16le').toString('base64')],
  };
}

/**
 * 実行する段を順に並べる。署名は内側から（実行ファイル・DLL → アプリ → インストーラー）で、その順は
 * `tauri bundle` が持つ。公証の後に staple し、最後に確かめる。
 */
export function plan({ env: given, platform, work, skipBuild = false }) {
  // 空の値は無いものとする。tauri は、空でも「設定がある」と読む（CI は、未登録の secret を空で渡す）。
  const env = Object.fromEntries(Object.entries(given).filter(([, value]) => value !== ''));
  const names = SIGNING[platform];
  if (!names) throw new SettingError('署名できるのは Windows と macOS です。');
  if (!names.some((name) => env[name])) {
    throw new SettingError(`署名の設定が何もありません。${DOC} の環境変数を設定してください。何も作っていません。`);
  }
  const settings = platform === 'darwin' ? macSettings(env) : windowsSettings(env);

  const steps = [];
  if (!skipBuild) {
    steps.push({
      label: '実行ファイルを作る（署名の設定は渡さない）',
      command: process.execPath,
      args: ['installer/build.mjs', '--no-bundle'],
      env: without(env, SECRETS),
    });
  }
  const extra = path.join(work, 'signing.json');
  const bundle = (bundles) =>
    tauri(
      ['bundle', '--ci', '--bundles', bundles, '--config', 'app/tauri.dist.conf.json', '--config', extra],
      platform,
    );

  if (platform === 'darwin') {
    const dmg = path.join('target', 'release', 'bundle', 'dmg', `${config.productName}_${version}_aarch64.dmg`);
    steps.push(
      {
        label: 'アプリを内側から署名して公証・staple し、dmg を作って署名する',
        ...bundle('app,dmg'),
        env: without(env, settings.unused),
      },
      { label: 'dmg を公証する', command: 'xcrun', args: ['notarytool', 'submit', dmg, '--wait', ...settings.notary], env },
      { label: 'dmg に staple する', command: 'xcrun', args: ['stapler', 'staple', dmg], env: without(env, SECRETS) },
      {
        label: '署名・公証・中身を確かめる',
        command: 'bash',
        args: ['installer/check-macos.sh', '--signed', dmg],
        env: without(env, SECRETS),
      },
    );
    return { steps, extra, config: { bundle: { macOS: { signingIdentity: env.SHIKI_MAC_SIGNING_IDENTITY } } } };
  }

  steps.push(
    {
      label: '実行ファイル・DLL・アンインストーラー・インストーラー・MSI をタイムスタンプ付きで署名する',
      ...bundle('nsis,msi'),
      env,
    },
    { label: '署名とタイムスタンプを確かめる', verify: true, env: without(env, SECRETS) },
  );
  return { steps, extra, config: { bundle: { windows: settings } } };
}

/** Windows の出来上がりのうち、今の版のもの。MSI の中の実行ファイルは、入れずに取り出して確かめる。 */
function windowsOutputs(work) {
  const bundle = path.join(DESKTOP, 'target', 'release', 'bundle');
  const [setup, msi] = [['nsis', '.exe'], ['msi', '.msi']].map(([dir, extension]) => {
    const name = readdirSync(path.join(bundle, dir)).find(
      (file) => file.includes(`_${version}_`) && file.endsWith(extension),
    );
    if (!name) throw new Error(`${dir} の出来上がりがありません`);
    return path.join(bundle, dir, name);
  });
  const extracted = path.join(work, 'msi');
  run({ command: 'msiexec', args: ['/a', msi, '/qn', `TARGETDIR=${extracted}`] });
  const inside = readdirSync(extracted, { recursive: true })
    .filter((file) => /\.(exe|dll)$/i.test(file))
    .map((file) => path.join(extracted, file));
  if (inside.length === 0) throw new Error('MSI の中に実行ファイルがありません');
  return [setup, msi, ...inside];
}

function run({ command, args, env }) {
  const result = spawnSync(command, args, { cwd: DESKTOP, stdio: 'inherit', env });
  if (result.status !== 0) throw new Error(`${path.basename(command)} が失敗しました（${result.status ?? result.error}）`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const work = mkdtempSync(path.join(tmpdir(), 'shiki-sign-'));
  try {
    const planned = plan({
      env: process.env,
      platform: process.platform,
      work,
      skipBuild: process.argv.includes('--skip-build'),
    });
    writeFileSync(planned.extra, JSON.stringify(planned.config));
    for (const step of planned.steps) {
      console.log(`== ${step.label}`);
      run(step.verify ? { ...verifySignatures(windowsOutputs(work)), env: step.env } : step);
    }
  } catch (error) {
    console.error(error instanceof SettingError ? error.message : `署名の途中で止まりました: ${error.message}`);
    process.exitCode = 1;
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}
