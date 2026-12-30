# Shiki Desktop と端末の登録・接続の契約

> 状態: 契約を先に決めた文書。**サーバーの API は未実装**（鍵の証明とトークンの部品だけが `crates/device` にある）。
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
| `jti` | 128 bit 以上の乱数。16〜128 文字。再試行のときも作り直す |
| `ath` | アクセストークンの SHA-256 を base64url（詰め文字なし）にしたもの |

証明は 4096 バイトまで。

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
- 応答を受け取れなかったときは、コードを使い回さず §3.1 からやり直す。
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
- サーバーは更新のたびに、端末と利用者がまだ有効かを確かめる。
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
Cookie と一緒に送った要求も断る。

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
- 引き換えには鍵の証明のヘッダが要るので、ほかのサイトの画面からは呼べない。`Origin` か Cookie が付いた要求は断る。
- 失敗したら、同じ券を使わず、新しい券をもらう。

`Set-Cookie` には、セッションと一緒に端末を示す Cookie が入る。WebView の中で本人がログインし直したとき、サーバーはこれを見て、
新しいセッションも同じ端末に結び付ける。別の人がログインしようとすると断る。アカウントを切り替えるときは、WebView のデータを消し、§3 からやり直す。

## 6. 失効

本人は設定の画面から、組織の管理者は管理の画面から、PC を外せる。アプリから直接外す API は無い。

- 失効は次の要求から効く。トークンの期限は待たない。その端末の Web のセッションも、次の要求から使えない。
- 利用者を Keycloak で無効にしたり消したりすると、その人の全端末が使えなくなる。遅くともアクセストークンの期限（5 分）で止まる。
  あとで有効に戻しても、端末は戻らない。登録し直す。
- 90 日使わなかった端末は、もう一度ログインが要る。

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
| 401 | `login_required` | 90 日使っていない、Keycloak のログインが切れた | §3 からログイン。同じ鍵を使ってよい |
| 401 | `device_revoked` | 失効した。利用者が無効になった | §6 |
| 403 | `registration_disabled` | 組織が登録を止めている | 管理者に聞くよう伝える |
| 403 | `forbidden` | この入口では呼べない | やり直さない |
| 409 | `device_limit` | 台数の上限 | 古い PC を外してもらう |
| 409 | `device_key_in_use` | その鍵は使えない | 新しい鍵で §3 から |
| 429 | `rate_limited` | 要求が多い | `Retry-After` の後 |
| 503 | `temporarily_unavailable` | サーバーか Keycloak が一時的に使えない | 間隔を延ばし、ばらつかせて再試行。何も消さない |

`device_revoked` は、正しい鍵で証明した端末にだけ返す。ほかの相手には `invalid_grant` か `invalid_token` を返し、端末があるかを教えない。
端末の機能を使わない環境では、すべて 404 になる。

## 8. 記録してはいけないもの

アプリもサーバーも、コード・PKCE の元の値・引換券・アクセストークン・更新用の情報・証明・Cookie・秘密の鍵を、ログ・trace・監査・
不具合の報告に残さない。調べるときは、端末の id と応答の要求 ID を使う。
