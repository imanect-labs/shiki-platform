// アプリに同梱する第三者ライセンスの一覧を、Cargo のメタデータから作る。
//
//   node installer/licenses.mjs [--target <triple>]
//
// 対象は、配るアプリに入る依存だけ（開発用・ビルド用の依存は入れない）。ライセンスの指定が無いクレートや、
// 本文を用意できないクレートがあれば失敗する。書き出し先は target/licenses/THIRD-PARTY-LICENSES.txt。
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.dirname(HERE);
const ROOT_PACKAGE = 'shiki-desktop';
export const OUTPUT = path.join(DESKTOP, 'target', 'licenses', 'THIRD-PARTY-LICENSES.txt');

// パッケージに本文を入れていないクレートに添える本文（installer/licenses/）。OR の指定では先頭から選ぶ。
const STOCK = ['MIT', 'BSD-3-Clause', 'MPL-2.0'];
const LICENSE_FILE = /^(licen[cs]e|copying|copyright|notice|unlicense)/i;
// 著作権や告知だけのファイル。これしか無いクレートは、本文が無いのと同じに扱う。
const NOTICE_ONLY = /^(copyright|notice)/i;

const stock = (name) => readFileSync(path.join(HERE, 'licenses', `${name}.txt`), 'utf8');
const normalize = (text) => text.replace(/\r\n/g, '\n').replace(/[ \t]+$/gm, '').trim();

/** アプリから、通常の依存だけをたどったクレート（自分たちのクレートは除く）。 */
export function shipped(metadata) {
  const packages = new Map(metadata.packages.map((p) => [p.id, p]));
  const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));
  const own = new Set(metadata.workspace_members);
  const root = metadata.workspace_members.find((id) => packages.get(id).name === ROOT_PACKAGE);
  if (!root) throw new Error(`${ROOT_PACKAGE} が cargo metadata にありません`);
  const seen = new Set();
  const queue = [root];
  while (queue.length > 0) {
    const id = queue.pop();
    if (seen.has(id)) continue;
    seen.add(id);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some((k) => k.kind === null)) queue.push(dep.pkg);
    }
  }
  return [...seen]
    .filter((id) => !own.has(id))
    .map((id) => packages.get(id))
    .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
}

/** パッケージに入っている文。本文にあたるファイルがあるかも返す。 */
function packaged(pkg) {
  const dir = path.dirname(pkg.manifest_path);
  const files = new Set();
  for (const name of readdirSync(dir).sort()) {
    if (!LICENSE_FILE.test(name)) continue;
    const file = path.join(dir, name);
    if (statSync(file).isDirectory()) {
      for (const inner of readdirSync(file).sort()) files.add(path.join(file, inner));
    } else {
      files.add(file);
    }
  }
  const declared = pkg.license_file ? path.resolve(dir, pkg.license_file) : null;
  if (declared && existsSync(declared)) files.add(declared);
  const texts = [];
  let body = false;
  for (const file of files) {
    const text = normalize(readFileSync(file, 'utf8'));
    if (!text) continue;
    texts.push(text);
    body ||= file === declared || !NOTICE_ONLY.test(path.basename(file));
  }
  return { texts, body };
}

function stockTexts(pkg) {
  const expression = pkg.license ?? '';
  const ids = expression.split(/[()\s/]+/).filter((id) => id && !['OR', 'AND', 'WITH'].includes(id));
  // AND はすべての本文が要る。OR はどれか 1 つでよい。
  const chosen = /\bAND\b/.test(expression)
    ? ids.every((id) => STOCK.includes(id)) ? ids : []
    : STOCK.filter((id) => ids.includes(id)).slice(0, 1);
  const holders = pkg.authors?.length ? pkg.authors.join(', ') : `the ${pkg.name} authors`;
  return chosen.map((id) => normalize(id === 'MPL-2.0' ? stock(id) : `Copyright (c) ${holders}\n\n${stock(id)}`));
}

export function render(metadata) {
  const problems = [];
  const entries = [];
  for (const pkg of shipped(metadata)) {
    const label = `${pkg.name} ${pkg.version}`;
    if (!pkg.license && !pkg.license_file) {
      problems.push(`${label}: ライセンスの指定がありません`);
      continue;
    }
    let { texts, body } = packaged(pkg);
    if (!body) {
      const added = stockTexts(pkg);
      texts = added.length > 0 ? [...added, ...texts] : [];
    }
    if (texts.length === 0) {
      problems.push(`${label}: 本文がパッケージに無く、用意した本文にも当たりません（${pkg.license}）`);
      continue;
    }
    const source = `https://crates.io/crates/${pkg.name}/${pkg.version}`;
    entries.push({ label, license: pkg.license ?? '（本文を参照）', source, texts });
  }
  if (problems.length > 0) throw new Error(problems.join('\n'));

  // Cargo のクレートではないが、アプリに入るもの。
  entries.push({
    label: 'Rust standard library',
    license: 'MIT OR Apache-2.0',
    source: 'https://github.com/rust-lang/rust',
    texts: [normalize(`Copyright (c) The Rust Project Contributors\n\n${stock('MIT')}`)],
  });
  if (entries.some((e) => e.label.startsWith('webview2-com-sys '))) {
    entries.push({
      label: 'Microsoft WebView2 SDK (WebView2Loader)',
      license: 'BSD-3-Clause',
      source: 'https://www.nuget.org/packages/Microsoft.Web.WebView2',
      texts: [normalize(stock('WebView2-SDK'))],
    });
  }

  const byText = new Map();
  for (const entry of entries) {
    for (const text of entry.texts) {
      if (!byText.has(text)) byText.set(text, []);
      byText.get(text).push(entry.label);
    }
  }
  const rule = '='.repeat(78);
  return [
    'このアプリに含まれる第三者のソフトウェア',
    'ソースコードは、各行の場所から入手できます。',
    '',
    ...entries.map((e) => `${e.label} — ${e.license} — ${e.source}`),
    '',
    ...[...byText].flatMap(([text, labels]) => [rule, `対象: ${labels.join(', ')}`, rule, '', text, '']),
  ].join('\n');
}

export function hostTarget() {
  return /^host: (.+)$/m.exec(execFileSync('rustc', ['-vV'], { cwd: DESKTOP, encoding: 'utf8' }))[1].trim();
}

export function write(target = hostTarget()) {
  const json = execFileSync(
    'cargo',
    ['metadata', '--locked', '--format-version', '1', '--filter-platform', target],
    { cwd: DESKTOP, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 },
  );
  const text = render(JSON.parse(json));
  mkdirSync(path.dirname(OUTPUT), { recursive: true });
  writeFileSync(OUTPUT, text);
  return text;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const at = process.argv.indexOf('--target');
  try {
    const text = write(at > 0 ? process.argv[at + 1] : undefined);
    console.log(`${OUTPUT}（${Math.round(Buffer.byteLength(text) / 1024)} KiB）`);
  } catch (error) {
    console.error(`第三者ライセンスの一覧を作れません:\n${error.message}`);
    process.exit(1);
  }
}
