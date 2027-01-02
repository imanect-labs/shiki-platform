# Shiki Desktop と端末の登録・接続の契約

> 状態: サーバーの側は実装済み（`crates/device`・`crates/api/src/device`）。PC 側のアプリはまだ無い。
> 既定では無効で、`device.enabled`・`device.public_origin`・`secrets.master_key_file` を設定した環境だけで動く（§9）。
> 設計の根拠は [Shiki Desktop 設計 §3](../shiki-desktop.md#3-認証と端末)、共通の考え方は
> [Connect / Ops 共通基盤 §3](../connect-ops-foundation.md#3-共通transportの契約)。

PC 側のアプリは、この文書だけを見て、登録・更新・本体画面へのログイン・失効の扱いを作れる。
例の値はすべて偽物で、`<...>` は置き換える所を表す。

## 1. 全体の流れ

1. アプリが PC の中で鍵を作る。
2. いつものブラウザでログインし、本人が「この PC を登録する」を押す。
3. アプリがコードを受け取り、鍵の証明を付けて登録する。
4. 以後は、5 分だけ使えるトークンと、要求ごとの鍵の証明で API を呼ぶ。
5. 本体画面を開くときは、引換券を Web のセッションの Cookie に換える。

端末は利用者 1 人に結び付く。登録しても、その人の権限は増えない。

### 1.1 URL

`<base>` は `https://<Shiki のホスト>/api`。ログインの開始だけは `/api` の外の `https://<Shiki のホスト>/auth/device/login`。
接続先はアプリの設定で決め、応答に書かれた別のホストへは移らない。HTTPS を使う（開発用の localhost を除く）。

### 1.2 製品ごとに分けるもの

後の Connect と Ops も同じ考え方の部品を使う。混ぜてはいけないものを先に分けておく。

| 共通にできるもの | 製品ごとに分けるもの |
| --- | --- |
| 鍵の証明の検証の手順、使い回しの検知 | 資格情報（端末の id・更新用の情報） |
| 端末の世代・期限・失効の考え方 | トークンの audience と、署名に使う鍵 |
| エラーの形、時計のずれの扱い | 信頼する鍵、登録を許す手順、呼べる API |

この文書が決めるのは Desktop だけである。Connect と Ops の証明の方式は決めない。

### 1.3 mTLS ではなく DPoP を使う理由

共通基盤は短命の mTLS 証明書を基本としている。Desktop は DPoP（[RFC 9449](https://www.rfc-editor.org/rfc/rfc9449)）にする。

- 企業のプロキシや手前の TLS の終端で、クライアント証明書がサーバーのアプリまで届かないことがある。DPoP は HTTP のヘッダなので届く。
- 証明書の発行局と、その更新・失効の運用が要らない。
- 接続そのものは縛れない。代わりに、要求ごとの署名で、使い回し・別の API への転用・別のトークンへの転用を断る。

## 2. 鍵と証明

### 2.1 端末の鍵

- 方式は ES256（P-256）だけ。端末ごと・アカウントごとに新しく作る。
- 秘密の鍵は OS の保管場所に置き、PC の外へ出さない。サーバーにも送らない。
- 鍵の指紋は、公開鍵の JWK Thumbprint（[RFC 7638](https://www.rfc-editor.org/rfc/rfc7638)・SHA-256・base64url・詰め文字なし）。

### 2.2 要求ごとの証明

端末の API を呼ぶたびに、新しい JWT を作って `DPoP` ヘッダに 1 つだけ付ける。

ヘッダ部:

```json
{ "typ": "dpop+jwt", "alg": "ES256", "jwk": { "kty": "EC", "crv": "P-256", "x": "<x>", "y": "<y>" } }
```

本体:

```json
{
  "htm": "POST",
  "htu": "https://shiki.example.com/api/device/token",
  "iat": 1800000000,
  "jti": "<要求ごとに新しい乱数>",
  "ath": "<トークンのハッシュ。トークンを付ける要求だけ>"
}
```

| 項目 | 決まり |
| --- | --- |
| `jwk` | 公開鍵だけ。秘密の部分（`d`）が入っていれば断る |
| `htm` | HTTP のメソッド（大文字） |
| `htu` | アプリが呼んだ公開の URL。`?` と `#` から後ろは付けない。サーバーは設定した公開の URL と比べる |
| `iat` | 今の時刻（UNIX 秒）。サーバーの時計との差は 60 秒まで |
| `jti` | 128 bit 以上の乱数。22〜128 文字（UUID でもよい）。再試行のときも作り直す |
| `ath` | アクセストークンの SHA-256 を base64url（詰め文字なし）にしたもの |

証明は 4096 バイトまで。

端末の API（`/api/device/*`）は、Cookie か `Origin` の付いた要求をすべて断る（403 `forbidden`）。アプリ本体の HTTP から、
Cookie を持たせずに呼ぶ。`/device/register`・`/device/token`・`/device/web-session` には `Authorization` も付けない。

### 2.3 時計のずれ

`iat` のずれが大きいと 401 `clock_skew` を返し、本文の `server_time`（UNIX 秒）に今の時刻を載せる。
アプリは差を覚え、`iat` に足して 1 回だけやり直す。PC の時計は変えない。覚えた差は、起動のたびに捨てる。

## 3. 登録

### 3.1 ログインの始め方

アプリは `127.0.0.1` の空いているポートで待ち受け、いつものブラウザで次を開く。アプリの中の WebView では開かない。

```text
GET https://shiki.example.com/auth/device/login
  ?redirect_uri=http://127.0.0.1:<port>/callback
  &state=<乱数>
  &code_challenge=<PKCE の S256>
  &code_challenge_method=S256
  &dpop_jkt=<鍵の指紋>
  &device_name=<PC の名前>
  &platform=<windows か macos>
```

- `redirect_uri` は `http://127.0.0.1:<port>/callback` の形だけ。`localhost` やほかのホストは断る。
- `device_name` は 1〜80 文字。本人が確認の画面で見る。URL に残るので、秘密の情報を入れない。

ログインの後、ブラウザに PC の名前と「この PC を登録する」の画面が出る。押すまで何も登録しない。

### 3.2 戻り

成功すると `http://127.0.0.1:<port>/callback?code=<コード>&state=<state>` に戻る。アプリは `state` が同じことを確かめ、すぐ待ち受けを閉じる。
コードは 60 秒・1 回限りで、鍵の指紋と PKCE に縛られる。

失敗は `?error=<符号>&state=<state>` で戻る。

| `error` | 意味 |
| --- | --- |
| `access_denied` | 本人が画面でやめた |
| `registration_disabled` | 組織が登録を止めている |
| `device_limit` | 登録できる台数を超える。設定の画面で古い PC を外してもらう |
| `offline_not_allowed` | Keycloak の設定で、この人は PC を登録できない（管理者に伝える） |

`redirect_uri` などの引数が正しくないときは、戻さずにブラウザへエラーを出す。

### 3.3 登録する

```http
POST /api/device/register
DPoP: <証明（ath なし）>
Content-Type: application/json

{ "code": "<コード>", "code_verifier": "<PKCE の元の値>", "app_version": "1.0.0", "os_version": "<OS の版>" }
```

201:

```json
{
  "device_id": "00000000-0000-4000-8000-000000000001",
  "refresh_token": "<更新用の情報>",
  "access_token": "<アクセストークン>",
  "token_type": "DPoP",
  "expires_in": 300
}
```

- `refresh_token` は OS の鍵の保管場所に置く。サーバーはハッシュだけを持つので、あとから取り出せない。
- サーバーは登録の直前に、利用者が今も有効で同じ組織にいるかを Keycloak に確かめる。違えば `invalid_grant` を返す。
- コードは、断られたときも 503 のときも使い切る。応答を受け取れなかったときも、同じコードは使わず §3.1 からやり直す。
- 同じ人が同じ鍵で登録し直すと、同じ `device_id` のまま世代が上がり、前のトークンはすべて使えなくなる。
- 失効した端末の鍵と、ほかの人が登録した鍵では登録できない。新しい鍵を作ってやり直す。

## 4. トークン

### 4.1 更新

```http
POST /api/device/token
DPoP: <証明（ath なし）>
Content-Type: application/json

{ "device_id": "<端末の id>", "refresh_token": "<更新用の情報>", "app_version": "1.0.0", "os_version": "<OS の版>" }
```

200: `{ "access_token": "...", "token_type": "DPoP", "expires_in": 300 }`

- `refresh_token` は更新しても変わらない。端末の鍵が無ければ使えない。
- サーバーは更新のたびに端末を確かめ、利用者がまだ有効かも Keycloak に確かめる（30 秒以内に確かめていれば省く）。
  省いたときの `expires_in` は、その分だけ短い。
- 期限の 1 分ほど前に更新する。同時に何本も送らない。

### 4.2 API を呼ぶ

```http
GET /api/device/me
Authorization: DPoP <アクセストークン>
DPoP: <証明（ath あり）>
```

200:

```json
{
  "device": { "id": "<端末の id>", "name": "<PC の名前>", "registered_at": "2027-01-15T08:00:00Z" },
  "user": { "id": "<利用者の id>" }
}
```

アクセストークンの中身はアプリが読まない。形は予告なく変わる。

端末のトークンで呼べるのは `GET /device/me` と `POST /device/web-ticket` だけである。ほかの API は断る。

## 5. 本体画面へのログイン

1. アプリが `POST /api/device/web-ticket` を §4.2 の形で呼ぶ。200: `{ "ticket": "<引換券>", "expires_in": 60 }`
2. **アプリ本体の HTTP** で引き換える（WebView からは呼ばない）。

   ```http
   POST /api/device/web-session
   DPoP: <証明（ath なし）>
   Content-Type: application/json

   { "ticket": "<引換券>" }
   ```

3. 204 の `Set-Cookie` を、属性（`HttpOnly`・`Secure`・`SameSite`・`Path`・期限）を変えずに、本体画面の WebView に入れる。
4. WebView で `https://<Shiki のホスト>/` を開く。

- 引換券は 60 秒・1 回限りで、もらった端末の鍵でしか使えない。URL・ログ・画面に出さない。
- 引き換えには鍵の証明のヘッダが要るので、ほかのサイトの画面からは呼べない。
- 失敗したら、同じ券を使わず、新しい券をもらう。

**WebView の中ではログインさせない。** 本体画面のセッションは、引換券で作るものだけである。

- `Set-Cookie` には、WebView の印の Cookie（`shiki_device`・秘密ではない）も入る。サーバーはこの印の付いたログインを、Keycloak へ
  送る前に断り、`/login?error=device_unavailable` に移す。
- 印がまだ無い WebView はサーバーには見分けられない。アプリは、WebView が `/login`・`/auth/` か Keycloak へ移ろうとしたら止め、
  1 からやり直す（セッションが切れたときも同じ）。
- パスキーの追加やパスワードの変更など、Keycloak の画面が要る操作は WebView の中ではできない。いつものブラウザで開いてもらう。
- アカウントを切り替えるときは、WebView のデータを消し、§3 からやり直す。

## 6. 失効

本人は設定の画面から、組織の管理者は管理の画面から、PC を外せる。アプリから直接外す API は無い。

- 失効は次の要求から効く。トークンの期限は待たない。その端末の Web のセッションも、次の要求から使えない。
- 失効の時点で開いていた接続（SSE・WebSocket）は、サーバーからは切らない。つなぎ直しは断る。アプリは `device_revoked` を
  受けたら、自分で接続を閉じる。
- 利用者を Keycloak で無効にしたり消したりすると、その人の全端末（ほかのテナントで登録したものも）が使えなくなる。
  遅くともアクセストークンの期限（5 分）で止まる。無効だったことにサーバーが気づいていれば、あとで有効に戻しても
  端末は戻らない。登録し直す。
- 無効だと分かったら、全テナントの端末を 1 回の書き込みで失効させる。登録の途中のものも、そこで断る。
- サーバーは、端末から何も来なくても見回る。端末を持つ人を確かめる間隔は約 5〜6 分で、次の条件がそろうときに限る（§9）。
  外れると間隔は延びる。
  - 端末を持つ人が 1,000 人まで
  - Keycloak の答えが平均 2 秒以内で返る
  - Keycloak と DB に届いている
- 見回りの間だけ無効にしてすぐ戻したときは、気づけず、端末がそのまま使えることがある。確実に止めるには、PC を外すか、Keycloak でその人を
  ログアウトさせる。
- サーバーが Keycloak に届かない間は確かめられないので、開いたままの Web のセッションは、手元のトークンの期限
  （Keycloak の `accessTokenLifespan`）まで続くことがある。
- なくした PC では、外すときに「全部のログインも切る」を選ぶ。Keycloak のログインとブラウザのセッションも終わり、
  ほかの PC ももう一度ログインが要る（登録は残る）。行った人・持ち主・成否は、やり直しも含めて監査に残る
  （`device.sign_out_all`）。
  管理者が選べるのは、その人が今も自分の組織にいると、Keycloak で確かめられたときだけ。組織を移った人は 403
  `owner_left_organization`、provisioner の設定が無く確かめられない環境では 403 `membership_unverifiable` で断る。
  どちらも、PC だけは外せる。
- 外した端末の offline のセッションは、使われないまま Keycloak に期限まで残る。トークンはサーバーが消していて、誰も使えない。
- 管理者が Keycloak で利用者をログアウトさせた端末、90 日使わなかった端末、組織を移った人の端末は、もう一度ログインが要る（`login_required`）。鍵はそのまま使える。

`device_revoked` を受けたら、アプリは更新用の情報・アクセストークン・端末の鍵・WebView のデータを消し、最初の画面に戻る。
通信の失敗や 5xx では消さない。

## 7. エラー

端末の API の本文は、どれも次の形にする。

```json
{ "status": 401, "title": "Unauthorized", "code": "token_expired", "message": "<利用者に見せてよい日本語>" }
```

分岐には `code` だけを使う。知らない `code` は、HTTP の状態で扱う。

| 状態 | `code` | 起きること | アプリがすること |
| --- | --- | --- | --- |
| 400 | `invalid_request` | 本文やヘッダの形が違う | やり直さない |
| 400 | `invalid_grant` | コード・引換券・更新用の情報が違う、切れた、使用済み | 登録なら §3、引換券なら新しい券。更新なら再ログイン |
| 401 | `invalid_proof` | 証明が無い・正しくない・使い回し | 新しい証明で 1 回だけ |
| 401 | `clock_skew` | 時計のずれ | §2.3 |
| 401 | `invalid_token` | トークンが正しくない・古い世代 | §4.1 の更新を 1 回だけ |
| 401 | `token_expired` | トークンの期限切れ | §4.1 の更新 |
| 401 | `login_required` | 90 日使っていない、Keycloak のログインが切れた、組織を移った | §3 からログイン。同じ鍵を使ってよい |
| 401 | `device_revoked` | 失効した。利用者が無効になった | §6 |
| 403 | `registration_disabled` | 組織が登録を止めている | 管理者に聞くよう伝える |
| 403 | `forbidden` | この入口では呼べない | やり直さない |
| 409 | `device_limit` | 台数の上限 | 古い PC を外してもらう |
| 409 | `device_key_in_use` | その鍵は使えない | 新しい鍵で §3 から |
| 503 | `temporarily_unavailable` | サーバーか Keycloak が一時的に使えない | 間隔を延ばし、ばらつかせて再試行。何も消さない。登録なら §3.1 から |

`device_revoked` は、正しい鍵で証明した端末にだけ返す。ほかの相手には `invalid_grant` か `invalid_token` を返し、端末があるかを教えない。
端末の機能を使わない環境では、端末の API・`/auth/device/*`・本人と管理者の PC の API は、すべて 404 になる。例外は
`GET /me/devices` と `GET /org-admin/devices/policy` の 2 つで、使えないことを画面に出すために 200（`available: false`）を返す。手前の中継が返す 429 や 502 には、この本文が無いことがある。

## 8. 記録してはいけないもの

アプリもサーバーも、コード・PKCE の元の値・引換券・アクセストークン・更新用の情報・証明・Cookie・秘密の鍵を、ログ・trace・監査・
不具合の報告に残さない。調べるときは、端末の id と応答の要求 ID を使う。

## 9. サーバーの設定

| 設定 | 意味 |
| --- | --- |
| `device.enabled`（`SHIKI__DEVICE__ENABLED`） | 端末の機能を開ける。既定は無効 |
| `device.public_origin`（`SHIKI__DEVICE__PUBLIC_ORIGIN`） | ブラウザとアプリから見た Shiki の origin（例 `https://shiki.example.com`）。`htu` と比べる |
| `device.max_per_user` | 1 人が登録できる台数。既定 10 |
| `device.idle_days` | 使わないと再ログインが要る日数。既定 90 |
| `secrets.master_key_file` | トークンの署名の鍵を作り、Keycloak のトークンを封じる。必須 |

鍵を作り直すと、発行済みのアクセストークンと登録済みの端末は使えなくなり、登録し直しが要る。Keycloak の側の設定は
[`deploy/keycloak/README.md`](../../deploy/keycloak/README.md#pc-の登録shiki-desktop) にある。

利用者がまだ有効かは、登録の直前、トークンの更新のたび、端末の Web のセッションでは 5 分に 1 回、サーバーが Keycloak に
確かめる（Keycloak は、利用者を無効にしても通知を送らない）。登録のときに受け取った offline のトークンを使い、PC には渡さない。
端末から何も来ない人は、サーバーが 1 分ごとに、5 分より長く確かめていない人を 200 人まで選び、同時に 8 人ずつ確かめる
（`crates/api/src/device/watch.rs`）。1 分に 200 人を確かめ切るには、1 人あたり平均 2.4 秒以内に終わる必要がある。
端末を持つ人が N 人なら、1 人を確かめる間隔はおよそ `max(5, N / 200)` 分に、最大 1 分を足した長さ。サーバーを増やすと、
確かめられる人数も増える。無効化を全テナントに反映する書き込みと見回りには、DB の `shiki_maintenance` のロールが要る。
無効化を台帳に書けないときは、確かめたテナントだけでも止め、残りは 10 分まで試し続ける（要求が切れても続く。その間に
サーバーも落ちれば失う）。見回りは、期限の切れた登録のコードと引換券も消す。見回りは、使っていない日数（`device.idle_days`）を延ばさない。

### 9.1 入口の手前で流量を絞る

`/api/device/register`・`/api/device/token`・`/api/device/web-session`・`/auth/device/login` は、ログインの前に誰でも呼べる。
サーバーは、コード・更新用の情報・引換券が合うまで何も書かないが、署名の検証と DB の読み取りは行う。手前の中継
（リバースプロキシや WAF）で、送信元ごとに回数を絞る。Shiki のサーバーと同梱の Compose には、その機能は無い。

### 9.2 Compose で動かすとき

[`deploy/compose/.env.example`](../../deploy/compose/.env.example) の「Shiki Desktop」の行を全部そろえる。
ログインの戻り先（`auth.redirect_uri`）は `device.public_origin` と同じ origin にし、親の鍵はホストのファイルを
`SHIKI_MASTER_KEY_HOST_FILE` で渡す。

### 9.3 入れるときと、前の版に戻すとき

- 全部のサーバーを新しい版にしてから `device.enabled` を有効にする。前の版は端末の API を持たない。
- 前の版に戻すときは、先に無効にする。端末の Web のセッションは、前の版が読めない形で Redis に置くので、混ざっても
  前の版が失効を確かめずに通すことはない（エラーになり、ログインし直しになる）。

### 9.4 テナントの名前を変えるとき

登録した PC は移せない。消してから移し、登録し直す。登録を止める設定は、テナントと一緒に移る。手順は
[テナント運用のガイド](../guides/tenant-ops.md#テナント名前空間の移行shiki-admin-retenant) にある。
