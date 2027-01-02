// 署名の鍵は使わない。作り物の値で、止まり方と段の順、秘密の渡し先を確かめる。
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { version } from './config.mjs';
import { plan } from './sign.mjs';

const work = '/tmp/work';
const mac = {
  SHIKI_MAC_SIGNING_IDENTITY: 'Developer ID Application: Test Only (TESTONLY)',
  APPLE_ID: 'test@example.invalid',
  APPLE_PASSWORD: 'not-a-password',
  APPLE_TEAM_ID: 'TESTONLY',
};
const windows = { SHIKI_WIN_SIGN_COMMAND: '["signer", "--file", "%1"]' };
const labels = (planned) => planned.steps.map((step) => step.args?.slice(0, 3).join(' ') ?? 'verify');

test('何も設定が無ければ、1 文で止まる（空の値も、無いのと同じ）', () => {
  const empty = { PATH: '/bin', SHIKI_MAC_SIGNING_IDENTITY: '', SHIKI_WIN_SIGN_COMMAND: '' };
  for (const platform of ['darwin', 'win32']) {
    assert.throws(() => plan({ env: empty, platform, work }), /署名の設定が何もありません/);
  }
});

test('使わない証明書の空の値は、tauri に渡さない', () => {
  const planned = plan({ env: { ...mac, APPLE_CERTIFICATE: '' }, platform: 'darwin', work });
  assert.ok(!('APPLE_CERTIFICATE' in planned.steps[1].env));
});

test('手元の APPLE_SIGNING_IDENTITY では署名しない（tauri は、設定よりこの環境変数を優先する）', () => {
  const planned = plan({ env: { ...mac, APPLE_SIGNING_IDENTITY: '-' }, platform: 'darwin', work });
  assert.ok(!('APPLE_SIGNING_IDENTITY' in planned.steps[1].env));
});

test('設定が足りなければ、足りないものを言って止まる', () => {
  const { APPLE_TEAM_ID: _, ...noTeam } = mac;
  assert.throws(() => plan({ env: noTeam, platform: 'darwin', work }), /公証の設定がそろっていません/);
  assert.throws(
    () => plan({ env: { ...mac, APPLE_CERTIFICATE: 'x' }, platform: 'darwin', work }),
    /両方を設定してください/,
  );
  assert.throws(
    () => plan({ env: { SHIKI_WIN_CERTIFICATE_THUMBPRINT: '00' }, platform: 'win32', work }),
    /SHIKI_WIN_TIMESTAMP_URL/,
  );
  assert.throws(
    () => plan({ env: { SHIKI_WIN_SIGN_COMMAND: '["signer"]' }, platform: 'win32', work }),
    /%1/,
  );
});

test('macOS: 秘密なしで作り、署名・公証してから dmg を公証し、staple して確かめる', () => {
  const planned = plan({ env: { ...mac, PATH: '/bin' }, platform: 'darwin', work });
  const dmg = `target/release/bundle/dmg/Shiki Desktop Preview_${version}_aarch64.dmg`;
  assert.deepEqual(labels(planned), [
    'installer/build.mjs --no-bundle',
    '--yes @tauri-apps/cli@2.13.1 bundle',
    `notarytool submit ${dmg}`,
    `stapler staple ${dmg}`,
    `installer/check-macos.sh --signed ${dmg}`,
  ]);
  const [build, bundle, , staple] = planned.steps;
  assert.deepEqual(build.env, { PATH: '/bin' });
  assert.equal(bundle.env.APPLE_PASSWORD, mac.APPLE_PASSWORD);
  assert.deepEqual(staple.env, { PATH: '/bin' });
  assert.equal(planned.config.bundle.macOS.signingIdentity, mac.SHIKI_MAC_SIGNING_IDENTITY);
});

test('Windows: タイムスタンプ付きで署名して、確かめる', () => {
  const env = {
    SHIKI_WIN_CERTIFICATE_THUMBPRINT: '00',
    SHIKI_WIN_TIMESTAMP_URL: 'http://timestamp.example.invalid',
  };
  const planned = plan({ env, platform: 'win32', work, skipBuild: true });
  assert.deepEqual(planned.config.bundle.windows, {
    certificateThumbprint: '00',
    digestAlgorithm: 'sha256',
    timestampUrl: env.SHIKI_WIN_TIMESTAMP_URL,
    tsp: true,
  });
  assert.equal(planned.steps.length, 2);
  assert.ok(planned.steps[1].verify);
  assert.deepEqual(planned.steps[1].env, {});

  const service = plan({ env: windows, platform: 'win32', work });
  assert.deepEqual(service.config.bundle.windows.signCommand, { cmd: 'signer', args: ['--file', '%1'] });
  assert.deepEqual(service.steps[0].env, {});
});
