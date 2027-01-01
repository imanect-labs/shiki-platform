// Windows で、両方のインストーラーを無人で 入れる → 上書き → 新しい版へ → 古い版は断る → 消す の順に確かめる。
// アプリは起動しない。build.mjs の後に、使い捨ての PC（CI）で動かす。
//
//   node installer/test-windows.mjs [--signed]
//
// この PC にアプリを入れて消し、アプリのデータのフォルダも消すので、CI の外では SHIKI_ALLOW_INSTALL_TEST=1 が要る。
import { spawnSync } from 'node:child_process';
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';

import { config, DESKTOP, tauri, version } from './config.mjs';
import { verifySignatures } from './sign.mjs';

const { productName: product, identifier, bundle } = config;
const binary = 'shiki-desktop.exe';
const newer = version.replace(/\d+$/, (patch) => Number(patch) + 1);
const env = process.env;

if (process.platform !== 'win32') throw new Error('Windows で動かします');
if (env.GITHUB_ACTIONS !== 'true' && env.SHIKI_ALLOW_INSTALL_TEST !== '1') {
  throw new Error('この PC にアプリを入れて消します。消してよい PC なら SHIKI_ALLOW_INSTALL_TEST=1 を付けてください');
}

const dataDirs = [path.join(env.APPDATA, identifier), path.join(env.LOCALAPPDATA, identifier)];
const userDir = path.join(env.LOCALAPPDATA, product);
const machineDir = path.join(env.ProgramFiles, product);
const userShortcuts = [
  path.join(env.APPDATA, 'Microsoft', 'Windows', 'Start Menu', 'Programs', `${product}.lnk`),
  path.join(env.USERPROFILE, 'Desktop', `${product}.lnk`),
];
const machineShortcuts = [
  path.join(env.ProgramData, 'Microsoft', 'Windows', 'Start Menu', 'Programs', product, `${product}.lnk`),
  path.join(env.PUBLIC, 'Desktop', `${product}.lnk`),
];

function powershell(script) {
  const encoded = Buffer.from(`$ProgressPreference='SilentlyContinue'\n${script}`, 'utf16le').toString('base64');
  const result = spawnSync('powershell', ['-NoProfile', '-NonInteractive', '-EncodedCommand', encoded], {
    encoding: 'utf8',
  });
  assert.equal(result.status, 0, `PowerShell が失敗しました: ${result.stderr}`);
  return result.stdout;
}

const RUN = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run';
const APPROVED = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run';
const PRODUCT_KEY = `Software\\${bundle.publisher}\\${product}`;

/** インストーラーが書くレジストリの今の状態。 */
function registry() {
  return JSON.parse(
    powershell(`
$ErrorActionPreference = 'SilentlyContinue'
$name = '${product}'
$roots = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall',
  'HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall',
  'HKLM:\\Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall'
$entries = @(Get-ChildItem $roots | Where-Object { $_.GetValue('DisplayName') -eq $name } | ForEach-Object {
  @{ hive = $_.Name.Split('\\')[0]; version = $_.GetValue('DisplayVersion'); publisher = $_.GetValue('Publisher') }
})
ConvertTo-Json -Depth 4 @{
  entries = $entries
  run = (Get-ItemProperty '${RUN}').$name
  approved = $null -ne (Get-ItemProperty '${APPROVED}').$name
  userKey = Test-Path 'HKCU:\\${PRODUCT_KEY}'
  userInstallDir = (Get-ItemProperty 'HKCU:\\${PRODUCT_KEY}').'(default)'
  machineInstallDir = (Get-ItemProperty 'HKLM:\\${PRODUCT_KEY}').InstallDir
}`),
  );
}

function enableAutostart(exe) {
  powershell(`
$ErrorActionPreference = 'Stop'
if (-not (Test-Path '${APPROVED}')) { New-Item -Path '${APPROVED}' -Force | Out-Null }
Set-ItemProperty -Path '${RUN}' -Name '${product}' -Value '"${exe}" --hidden'
Set-ItemProperty -Path '${APPROVED}' -Name '${product}' -Type Binary -Value ([byte[]](2,0,0,0,0,0,0,0,0,0,0,0))`);
}

function disableAutostart() {
  powershell(`
$ErrorActionPreference = 'SilentlyContinue'
Remove-ItemProperty -Path '${RUN}' -Name '${product}'
Remove-ItemProperty -Path '${APPROVED}' -Name '${product}'
exit 0`);
}

// 利用者のデータの代わり。設定と、WebView2 が持つログインの状態。
const markers = [path.join(dataDirs[0], 'settings.json'), path.join(dataDirs[1], 'EBWebView', 'marker')];
function seedData() {
  for (const file of markers) {
    mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, '{}');
  }
}

const files = (dir) => readdirSync(dir, { recursive: true }).sort();

const work = mkdtempSync(path.join(tmpdir(), 'shiki-install-'));

function installer(dir, extension, wanted) {
  const name = readdirSync(dir).find((file) => file.includes(`_${wanted}_`) && file.endsWith(extension));
  assert.ok(name, `${dir} に ${wanted} の ${extension} がありません`);
  return path.join(dir, name);
}

/** 上げる・下げるを確かめるための、版だけが新しいインストーラー（中の実行ファイルは同じ）。 */
function bundleNewer() {
  // 移し替えは同じドライブの中で行う（CI の Windows は、作業フォルダと一時フォルダのドライブが違う）。
  const out = path.join(DESKTOP, 'target', 'release', 'bundle');
  const kept = `${out}-current`;
  const made = `${out}-newer`;
  const override = path.join(work, 'newer.json');
  writeFileSync(override, JSON.stringify({ version: newer }));
  renameSync(out, kept);
  try {
    const { command, args } = tauri(
      ['bundle', '--ci', '--bundles', 'nsis,msi', '--config', 'app/tauri.dist.conf.json', '--config', override],
    );
    assert.equal(spawnSync(command, args, { cwd: DESKTOP, stdio: 'inherit' }).status, 0, '新しい版を作れません');
    renameSync(out, made);
  } finally {
    rmSync(out, { recursive: true, force: true });
    renameSync(kept, out);
  }
  return {
    setup: installer(path.join(made, 'nsis'), '.exe', newer),
    msi: installer(path.join(made, 'msi'), '.msi', newer),
  };
}

const run = (command, args) => spawnSync(command, args, { stdio: 'inherit' }).status;
const setup = (exe) => run(exe, ['/S']);

function msiexec(action, msi) {
  const log = path.join(work, 'msi.log');
  const status = run('msiexec', [action, msi, '/qn', '/norestart', '/l*v', log]);
  return { status, log };
}

function msiOk(action, msi) {
  const { status, log } = msiexec(action, msi);
  if (status !== 0) console.error(readFileSync(log, 'utf16le').split('\n').slice(-80).join('\n'));
  assert.equal(status, 0, `msiexec ${action} が失敗しました`);
}

function assertInstalled(hive, dir, expected, installed, shortcuts) {
  const state = registry();
  assert.deepEqual(
    state.entries.map((e) => [e.hive, e.version, e.publisher]),
    [[hive, expected, bundle.publisher]],
    'アンインストールの登録',
  );
  assert.deepEqual(files(dir), [...installed].sort(), `${dir} の中身`);
  for (const link of shortcuts) assert.ok(existsSync(link), `ショートカットがありません: ${link}`);
  return state;
}

function assertRemoved(dir, shortcuts) {
  const state = registry();
  assert.deepEqual(state.entries, [], 'アンインストールの登録が残っています');
  assert.ok(!existsSync(dir), `${dir} が残っています`);
  for (const link of shortcuts) assert.ok(!existsSync(link), `ショートカットが残っています: ${link}`);
  assert.ok(!state.run, 'ログイン時の起動が残っています');
  assert.ok(!state.approved, 'ログイン時の起動の印が残っています');
  assert.ok(!state.userKey && !state.machineInstallDir, 'アプリのレジストリのキーが残っています');
  for (const file of markers) assert.ok(existsSync(file), `利用者のデータが消えています: ${file}`);
}

/** 片付けは失敗しても msiexec が成功を返すので、落ちたときは、その部分の記録を出す。 */
function withCleanupLog(check) {
  try {
    check();
  } catch (error) {
    const lines = readFileSync(path.join(work, 'msi.log'), 'utf16le').split(/\r?\n/);
    console.error(lines.filter((line) => /Shiki\w*Autostart|WixQuietExec/.test(line)).join('\n'));
    throw error;
  }
}

const signed = process.argv.includes('--signed');
function assertSigned(paths) {
  if (!signed) return;
  const { command, args } = verifySignatures(paths);
  assert.equal(run(command, args), 0, '署名がありません');
}

const step = (label) => console.log(`== ${label}`);

assert.deepEqual(registry().entries, [], 'もう入っています');
for (const dir of [...dataDirs, userDir, machineDir]) assert.ok(!existsSync(dir), `${dir} がもうあります`);

const bundleDir = path.join(DESKTOP, 'target', 'release', 'bundle');
const current = {
  setup: installer(path.join(bundleDir, 'nsis'), '.exe', version),
  msi: installer(path.join(bundleDir, 'msi'), '.msi', version),
};
const next = bundleNewer();

// 利用者ごとのインストーラー
const userFiles = ['THIRD-PARTY-LICENSES.txt', binary, 'uninstall.exe'];
const userExe = path.join(userDir, binary);
const userCheck = (expected) => assertInstalled('HKEY_CURRENT_USER', userDir, expected, userFiles, userShortcuts);
// そのまま起動すると、アンインストーラーは写しを起動してすぐ戻る。自分で写して `_?=` を付けると、終わるまで待てる。
// `_?=` は引用符を付けずに最後に書く決まりなので、引数はそのまま渡す（一時フォルダのパスに空白は無い）。
const uninstallUser = (...flags) => {
  const copy = path.join(work, 'uninstall.exe');
  copyFileSync(path.join(userDir, 'uninstall.exe'), copy);
  const result = spawnSync(copy, ['/S', ...flags, `_?=${userDir}`], {
    stdio: 'inherit',
    windowsVerbatimArguments: true,
  });
  assert.equal(result.status, 0, 'アンインストールに失敗しました');
};

step('利用者ごと: 無人で入れる');
assert.equal(setup(current.setup), 0);
assert.ok(!userCheck(version).userInstallDir, 'MSI が読む入れ先の値が残っています');
assertSigned([userExe, path.join(userDir, 'uninstall.exe')]);
// 配る実行ファイルに、テスト用の口と、作った PC の利用者のフォルダが入っていないこと。
const built = readFileSync(userExe);
assert.ok(!built.includes('SHIKI_DESKTOP_E2E'), 'e2e フィーチャが入っています');
assert.ok(!built.includes(env.USERPROFILE), '利用者のフォルダのパスが残っています');
enableAutostart(userExe);
step('利用者ごと: 同じ版を上書きする');
assert.equal(setup(current.setup), 0);
userCheck(version);
step('利用者ごと: 新しい版にする');
assert.equal(setup(next.setup), 0);
assert.ok(userCheck(newer).run, '版を上げたら、ログイン時の起動が消えました');
step('利用者ごと: 古い版は断る');
assert.notEqual(setup(current.setup), 0);
userCheck(newer);
step('利用者ごと: 消す（データは残る）');
seedData();
uninstallUser();
assertRemoved(userDir, userShortcuts);
step('利用者ごと: データも消すと指定して消す');
assert.equal(setup(current.setup), 0);
uninstallUser('/DELETEAPPDATA');
for (const dir of dataDirs) assert.ok(!existsSync(dir), `${dir} が残っています`);

// 管理者が配る MSI
const machineFiles = ['THIRD-PARTY-LICENSES.txt', binary, `Uninstall ${product}.lnk`];
const machineExe = path.join(machineDir, binary);
const machineCheck = (expected) =>
  assertInstalled('HKEY_LOCAL_MACHINE', machineDir, expected, machineFiles, machineShortcuts);

step('MSI: 無人で入れる');
msiOk('/i', current.msi);
assert.equal(machineCheck(version).machineInstallDir, `${machineDir}\\`);
assertSigned([machineExe]);
enableAutostart(machineExe);
step('MSI: 同じ版をもう一度入れる');
msiOk('/i', current.msi);
machineCheck(version);
step('MSI: 新しい版に置き換える');
msiOk('/i', next.msi);
assert.ok(machineCheck(newer).run, '版を上げたら、ログイン時の起動が消えました');
step('MSI: 古い版は断る');
assert.notEqual(msiexec('/i', current.msi).status, 0);
machineCheck(newer);
step('MSI: 消す（データは残る）');
seedData();
msiOk('/x', next.msi);
withCleanupLog(() => assertRemoved(machineDir, machineShortcuts));
step('MSI: ほかの場所を指すログイン時の起動は残す');
msiOk('/i', current.msi);
enableAutostart(userExe);
msiOk('/x', current.msi);
assert.ok(registry().run, '利用者ごとの版の起動の登録まで消しました');

disableAutostart();
for (const dir of [...dataDirs, work]) rmSync(dir, { recursive: true, force: true });
console.log('OK');
