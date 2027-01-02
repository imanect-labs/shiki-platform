//! `web_fetch` ツール（Phase 4 web ツール・ホストネイティブ取得・issue #348 / #405）。
//!
//! HTTP GET はサンドボックスを介さずホスト側の reqwest で撃つ（Pyodide 初期化 ~6s の
//! オーバーヘッドを外す）。**egress の封じ込めはポリシ層で等価に維持する**:
//! - **アプリ層の一次防壁**: [`validate_url`] が http/https 以外・userinfo 付き・IP リテラル・
//!   単一ラベル名・localhost/.local/.internal 等を拒否（SSRF の素地を断つ）。
//! - **解決後 IP の再検証＋アドレス固定**（DNS リバインディング対策）: 名前解決の結果が
//!   全て公開 IP であることを確認し（[`net_guard::ensure_all_public`]）、**その検証済み
//!   アドレスへ接続を固定する**（接続時に再解決させない）。検証と接続で解決結果が変わる
//!   攻撃はここでしか塞げない。
//! - **リダイレクト非追従**（PIT-36）: 検証を迂回する誘導を遮断する。3xx は Location を
//!   観測として返し、モデルが改めて（＝再検証を通して）取得できるようにする。
//! - **シークレット非添付・環境のプロキシ非経由**: 資格情報を載せず、環境プロキシで
//!   アドレス固定を迂回されない（`no_proxy`）。外へ出るのに中継が要る環境では、運用者が設定で明示した中継だけを
//!   通す（[`WebFetchTool::with_proxy`]・GAP-72）。中継には検証済みの IP アドレスへの CONNECT を頼み（名前を渡さない）、
//!   TLS はトンネルの中で URL の名前で結ぶ（`sandbox_client::egress_proxy`）。
//! - 応答は untrusted（PIT-23）。実行経路は作らず、サイズ上限を課す。
//!
//! # コンテキスト効率（#405）
//!
//! 取得本文は**そのままモデルへ渡さない**。生 HTML は先頭が `<head>`・CSS・JSON-LD・ナビで、
//! 本文は中盤にある。旧実装（生 HTML の先頭 16KiB 切り）では**本文が 1 文字も入らない**ことが
//! 普通に起き、4,000 トークン払って収穫ゼロだった。現在は 4 段で処理する:
//!
//! 1. [`decode`] — Content-Type / meta / BOM から文字コードを決める（Shift_JIS の国内サイト対策）
//! 2. [`extract`] — ノイズ除去 → 本文特定（Readability 相当）→ Markdown 化
//! 3. [`doc`] — PDF/Office は ingestion-worker（Docling）へ回す。**URL ではなくバイト列を渡す**
//! 4. [`render`] — 自己要約ヘッダ ＋ query 絞り込み ／ offset 続き読み（境界は [`envelope`]）

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use authz::AuthContext;
use rag::DocumentParser;
use sandbox_client::egress_proxy::{EgressProxy, ProxyTunnel};
use sandbox_client::net_guard::{self, HostResolver, SystemResolver};

use super::public_fetch::{self, read_capped, ConnectError, PinError};

pub(crate) use render::Page;

use crate::tool::{Tool, ToolError, ToolOutcome};

use web_access::decode;
mod doc;
mod envelope;

/// 封筒の開き・閉じタグ（ページ由来の本文の境界）。出所の判定（回答の画像・#1044）が参照する正本。
pub const PAGE_OPEN: &str = envelope::OPEN;
/// 封筒の閉じタグ。ページ由来の本文の同じ文字列は実体参照に潰すので、最初のものが本物。
pub const PAGE_CLOSE: &str = envelope::CLOSE;
mod extract;
mod extract_code;
mod extract_dom;
mod extract_limits;
mod extract_markdown;
mod extract_sink;
mod extract_table;
mod extract_urls;
mod input;
mod render;
mod sections;
#[cfg(test)]
pub(crate) use extract_limits::MAX_DEPTH as MAX_HTML_DEPTH;

use input::{
    file_name_of, is_html, is_textual, parse_options, sniff_html, validate_url, FetchTarget,
};

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod tests_documents;
#[cfg(test)]
mod tests_efficiency;
#[cfg(test)]
mod tests_proxy;

/// テキスト応答の読み取り上限（モデル向け整形上限は [`render`] が別途掛ける）。
const FETCH_BODY_CAP: usize = 256 * 1024;

/// PDF/Office の読み取り上限。テキストと違い「本文の密度」がバイト数に比例しないため
/// 別枠で広く取る（worker 側の `max_download_bytes` より小さく保つ）。
const FETCH_DOC_CAP: usize = 16 * 1024 * 1024;

/// モデルへ渡す本文の既定上限（**文字**数。バイトではない）。
///
/// 日本語は 1 文字 3 バイトで、バイト上限だと英語ページの 1/3 しか読めなかった。
/// 抽出後の Markdown は生 HTML の 1/10 前後になるため、文字数を増やしても
/// 実トークンは旧実装より小さい。
const DEFAULT_MAX_CHARS: usize = 12_000;

/// `offset` に許す上限（桁を打ち間違えた指定で無を返さないためのサニティ）。
const MAX_OFFSET: usize = 10_000_000;

/// `query` の上限（長文を投げられても照合語は増えない）。
const MAX_QUERY_CHARS: usize = 200;

/// 1 リクエストの上限（接続〜読み切りまで）。
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

// 接続確立・名前解決の期限は public_fetch（CONNECT_TIMEOUT / RESOLVE_TIMEOUT）が持つ。

const USER_AGENT: &str = "shiki-web-fetch/1.0";

/// `web_fetch` ツール（ホストネイティブ取得・宛先は解決後 IP 検証＋アドレス固定）。
pub struct WebFetchTool {
    resolver: Arc<dyn HostResolver>,
    /// PDF/Office を読むための Docling 経路（未配線ならバイナリ文書は従来どおり拒否）。
    parser: Option<Arc<dyn DocumentParser>>,
    /// モデルへ渡す本文の上限（文字）。
    max_chars: usize,
    /// 運用者が設定した外への送信の中継（`egress.proxy_url`・無ければ直接つなぐ・GAP-72）。
    proxy: Option<EgressProxy>,
    /// **テスト専用**の解決後 IP 検証スキップ（ループバックのスタブサーバへ繋ぐため）。
    /// `cfg(test)` 限定なのでリリースビルドにはこのフィールド自体が存在しない。
    #[cfg(test)]
    skip_addr_guard: bool,
}

impl WebFetchTool {
    #[must_use]
    pub fn new() -> Self {
        Self::with_resolver(Arc::new(SystemResolver))
    }

    /// リゾルバを差し替える（既定は OS の DNS）。
    #[must_use]
    pub fn with_resolver(resolver: Arc<dyn HostResolver>) -> Self {
        WebFetchTool {
            resolver,
            parser: None,
            max_chars: DEFAULT_MAX_CHARS,
            proxy: None,
            #[cfg(test)]
            skip_addr_guard: false,
        }
    }

    /// PDF/Office を読めるようにする（ingestion-worker の `DocumentParser`・#405）。
    ///
    /// 渡すのは**取得済みバイト列**で、URL は worker へ渡らない（`doc` モジュール参照）。
    #[must_use]
    pub fn with_parser(mut self, parser: Arc<dyn DocumentParser>) -> Self {
        self.parser = Some(parser);
        self
    }

    /// 外への送信の中継を通す（`egress.proxy_url`・GAP-72）。検証済みのアドレスがすべて公開の IP のときだけ通す。
    #[must_use]
    pub fn with_proxy(mut self, proxy: Option<EgressProxy>) -> Self {
        self.proxy = proxy;
        self
    }

    /// モデルへ渡す本文の上限（文字）を差し替える。
    #[must_use]
    pub fn with_max_chars(mut self, max_chars: usize) -> Self {
        if max_chars > 0 {
            self.max_chars = max_chars;
        }
        self
    }

    /// 検証済みのアドレスにだけつなぐ HTTP の部品を組む（中継を使う設定なら、そのトンネルも返す・GAP-72）。
    ///
    /// トンネルは取得を終えるまで持つ（落とすと閉じる）。中継が開けなければ、取得の失敗の結果を返す（中継の場所と
    /// 資格情報は出さない）。
    async fn client_for(
        &self,
        target: &FetchTarget,
        addrs: &[SocketAddr],
    ) -> Result<Result<(reqwest::Client, Option<ProxyTunnel>), ToolOutcome>, ToolError> {
        // 組み立て（中継のトンネル・アドレス固定・リダイレクト非追従・環境プロキシ非経由）は回答の画像の代理取得と
        // 共有する（public_fetch::connect・#1044）。
        match public_fetch::connect(
            target,
            addrs,
            self.proxy.as_ref(),
            FETCH_TIMEOUT,
            USER_AGENT,
        )
        .await
        {
            Ok(connected) => Ok(Ok(connected)),
            Err(ConnectError::Proxy(e)) => {
                if let Some(proxy) = &self.proxy {
                    tracing::warn!(target: "web_fetch", proxy = %proxy.endpoint(), url = %target.url,
                        reason = ?e, "中継のトンネルを開けませんでした");
                }
                Ok(Err(ToolOutcome::error(format!(
                    "取得に失敗しました: {}",
                    e.message()
                ))))
            }
            Err(ConnectError::Client(e)) => {
                Err(ToolError::Unavailable(format!("http client: {e}")))
            }
        }
    }

    /// 解決結果を検証する（**接続先を確定させる唯一の関門**）。
    ///
    /// テスト版（下）だけが `self` を読むが、呼び出し側を分岐させないためシグネチャを揃える。
    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn guard(&self, addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, &'static str> {
        net_guard::ensure_all_public(addrs)
    }

    #[cfg(test)]
    fn guard(&self, addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, &'static str> {
        if self.skip_addr_guard {
            return Ok(addrs);
        }
        net_guard::ensure_all_public(addrs)
    }
}

/// 取得先の確定の失敗をツールの誤りに写す（文言は public_fetch の関門と同じ・#1044）。
fn pin_error(e: PinError) -> ToolError {
    match e {
        PinError::ResolveTimeout => {
            ToolError::Invalid("URL が不正です: 名前解決がタイムアウトしました".into())
        }
        PinError::Resolve(e) => ToolError::Invalid(format!("URL が不正です: {e}")),
        PinError::Rejected(e) => ToolError::Invalid(format!("取得先が拒否されました: {e}")),
    }
}

#[cfg(test)]
impl WebFetchTool {
    /// ループバックのスタブサーバへ繋ぐテスト用（解決後 IP の検証を外す・`web_translate` のテストが使う）。
    pub(crate) fn loopback_for_tests(addr: SocketAddr) -> Self {
        let (mut tool, _) = tests::tool_with(vec![addr]);
        tool.skip_addr_guard = true;
        tool
    }
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl Tool for WebFetchTool {
    #[allow(clippy::unnecessary_literal_bound)]
    fn name(&self) -> &str {
        crate::vocab::ToolName::WebFetch.as_str()
    }

    fn description(&self) -> &str {
        // PDF が読めるかは配線依存。宣伝と実体を一致させる（PIT-51 と同じ考え方）。
        if self.parser.is_some() {
            "URL のページを取得し、本文を抽出して Markdown で返す（広告・ナビ・スクリプトは除去済み・\
             リダイレクトは追従しない）。PDF や Office 文書も本文を抽出できる。web_search で得た URL の\
             内容を読むときに使う。長いページは query に知りたい論点を書くと関連する節だけ返り、\
             結果に続きの位置が示されたら offset で続きを読める。取得できるのは公開ホストの http/https のみで、内部ネットワークへは通信しない。\
             本文の画像は ![説明](URL) で残る。説明に役立つ図・写真は、その記法を URL ごと一字一句そのまま\
             回答に書くと会話に表示される（取得したページに無い URL・書き換えた URL の画像は表示されない）。"
        } else {
            "URL のページを取得し、本文を抽出して Markdown で返す（広告・ナビ・スクリプトは除去済み・\
             リダイレクトは追従しない）。web_search で得た URL の内容を読むときに使う。\
             長いページは query に知りたい論点を書くと関連する節だけ返り、\
             結果に続きの位置が示されたら offset で続きを読める。\
             取得できるのは公開ホストの http/https のみで、内部ネットワークへは通信しない。\
             本文の画像は ![説明](URL) で残る。説明に役立つ図・写真は、その記法を URL ごと一字一句そのまま\
             回答に書くと会話に表示される（取得したページに無い URL・書き換えた URL の画像は表示されない）。"
        }
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "取得する URL（http/https）" },
                "query": {
                    "type": "string",
                    "description": "知りたい論点（任意）。長いページから関連する節だけを抜き出す。\
                                    ページ全体が要るときは指定しない。"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "続きを読む開始位置（任意・文字単位）。前回の結果に\
                                    続きの位置（offset=…）が示されたときだけ、その値をそのまま渡す。"
                }
            },
            "required": ["url"],
            "additionalProperties": false
        })
    }

    // 読み取りのみ・シークレット非添付・宛先は公開ホストに限定。確認不要。
    fn requires_confirmation(&self) -> bool {
        false
    }

    // 冪等な read（副作用なし）。同一ステップ内で他の read と並列実行してよい（#349）。
    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(
        &self,
        ctx: &AuthContext,
        input: serde_json::Value,
        _trace_id: Option<&str>,
    ) -> Result<ToolOutcome, ToolError> {
        let url_input = input
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| ToolError::Invalid("missing 'url'".into()))?;
        let options = parse_options(&input);
        let fetched = match self.fetch(ctx, url_input).await? {
            Fetched::Page(fetched) => fetched,
            Fetched::Observation(outcome) => return Ok(outcome),
        };
        let FetchedPage {
            page,
            url,
            status,
            content_type,
            source_capped,
            bytes_in,
        } = fetched;
        let target_url = url.as_str();

        let rendered = render::render(
            &page,
            &render::RenderOpts {
                url: target_url,
                status,
                content_type: content_type.as_deref(),
                query: options.query.as_deref(),
                offset: options.offset,
                max_chars: self.max_chars,
                source_capped,
            },
        );
        // 削減率の回帰検知（抽出が壊れると静かにトークンだけ焼けるため観測する）。
        tracing::info!(
            target: "web_fetch",
            url = %target_url,
            status,
            kind = page.kind,
            extractor = page.extractor,
            clipped = page.clipped,
            encoding = %page.encoding,
            bytes_in,
            chars_body = page.body.chars().count(),
            chars_out = rendered.chars().count(),
            "web_fetch 抽出完了"
        );
        // エラーページ（404・ボット除けの 403 等）は出典にしない（根拠にならない）。
        if !(200..300).contains(&status) {
            return Ok(ToolOutcome::ok(crate::cite::defuse(&rendered).into_owned()));
        }
        Ok(cited(&page, target_url, &rendered))
    }
}

/// 取得〜抽出の結果（`web_fetch` と `web_translate` が共有する・取得経路を二重実装しない）。
pub(crate) enum Fetched {
    /// 本文を取り出せたページ（エラーステータスのページも含む）。
    Page(FetchedPage),
    /// モデルへそのまま返す観測（リダイレクト・テキストでない応答・取得や解析の失敗）。
    Observation(ToolOutcome),
}

/// 取り出した本文と、取得の事実（こちらが観測した値）。
pub(crate) struct FetchedPage {
    pub page: Page,
    /// 取得した URL（検証済みの正規形）。
    pub url: reqwest::Url,
    pub status: u16,
    pub content_type: Option<String>,
    /// 取得上限で本文が切れたか。
    pub source_capped: bool,
    /// 読み込んだバイト数（観測用）。
    pub bytes_in: usize,
}

impl WebFetchTool {
    /// URL を検証して取得し、本文を取り出す（**ガード付き取得の唯一の経路**・PIT-48）。
    ///
    /// 名前解決 → 解決後 IP の検証 → 検証済みアドレスへの接続 → 上限付き読み込み → 抽出。
    /// `web_translate` もこの関数を呼ぶ（ガードを二重実装しない）。
    pub(crate) async fn fetch(
        &self,
        ctx: &AuthContext,
        url_input: &str,
    ) -> Result<Fetched, ToolError> {
        self.fetch_with_cap(ctx, url_input, FETCH_BODY_CAP).await
    }

    /// [`Self::fetch`] のテキスト応答の読み取り上限を指定する版（`web_translate` は部に分けて
    /// 続きを訳せるので広く取る）。PDF/Office の上限（`FETCH_DOC_CAP`）は変えない。
    pub(crate) async fn fetch_with_cap(
        &self,
        ctx: &AuthContext,
        url_input: &str,
        text_cap: usize,
    ) -> Result<Fetched, ToolError> {
        let mut target = validate_url(url_input)?;

        // 名前解決 → 解決後 IP の検証。以降の接続は「この検証済みアドレス」に固定する
        // （関門は public_fetch に一本化・画像プロキシと共有する・#1044）。
        let mut verified =
            public_fetch::resolve_verified(self.resolver.as_ref(), &target, |addrs| {
                self.guard(addrs)
            })
            .await;
        // `www.` 抜きの名前が引けないサイト（soumu.go.jp 等）は `www.` 付きで取り直す（main の 17c25951）。
        // 候補も同じ関門（解決後 IP の検証・アドレス固定）を通る。取れた URL は結果の見出しに出る。
        if matches!(verified, Err(PinError::Resolve(_))) {
            if let Some(alt) = public_fetch::www_variant(&target) {
                let retried =
                    public_fetch::resolve_verified(self.resolver.as_ref(), &alt, |addrs| {
                        self.guard(addrs)
                    })
                    .await;
                if retried.is_ok() {
                    target = alt;
                    verified = retried;
                }
            }
        }
        let addrs = verified.map_err(pin_error)?;

        // 外へ出るのに中継が要る環境では、検証済みのアドレスへのトンネルを先に開く（取得を終えるまで持つ・GAP-72）。
        let (client, _tunnel) = match self.client_for(&target, &addrs).await? {
            Ok(v) => v,
            Err(refused) => return Ok(Fetched::Observation(refused)),
        };

        let response = match client.get(target.url.clone()).send().await {
            Ok(r) => r,
            Err(e) => {
                return Ok(Fetched::Observation(ToolOutcome::error(format!(
                    "取得に失敗しました: {e}"
                ))));
            }
        };

        let status = response.status();
        let content_type = header(&response, reqwest::header::CONTENT_TYPE);
        let location = header(&response, reqwest::header::LOCATION);

        // **3xx のときだけ**リダイレクト扱いにする（201/200 等が付ける Location で本文を捨てない）。
        if let (true, Some(loc)) = (status.is_redirection(), location) {
            let mut head = format!("HTTP {} | {}", status.as_u16(), target.url);
            let _ = write!(
                head,
                "\nLocation: {loc}\n（リダイレクトは追従しません。必要なら上の URL を取得し直してください）"
            );
            return Ok(Fetched::Observation(ToolOutcome::ok(head)));
        }

        let declared_doc = doc::classify(content_type.as_deref(), &target.url);
        if !is_textual(content_type.as_deref()) && declared_doc.is_none() {
            return Ok(Fetched::Observation(ToolOutcome::error(format!(
                "HTTP {} | {} | {}\nテキストではないため本文を返しません",
                status.as_u16(),
                content_type.as_deref().unwrap_or("(Content-Type なし)"),
                target.url
            ))));
        }
        if declared_doc.is_some() && self.parser.is_none() {
            return Ok(Fetched::Observation(ToolOutcome::error(format!(
                "HTTP {} | {} | {}\n文書解析（Docling）が未配線のため本文を返せません",
                status.as_u16(),
                content_type.as_deref().unwrap_or("(Content-Type なし)"),
                target.url
            ))));
        }

        let cap = if declared_doc.is_some() {
            FETCH_DOC_CAP
        } else {
            text_cap
        };
        let (body, source_capped) = match read_capped(response, cap).await {
            Ok(v) => v,
            Err(e) => {
                return Ok(Fetched::Observation(ToolOutcome::error(format!(
                    "HTTP {} | {}\n本文の読み取りに失敗: {e}",
                    status.as_u16(),
                    target.url
                ))))
            }
        };

        // 宣言も拡張子も外れる配信（Content-Type 無しで PDF を返す等）への最後の砦。
        let doc_type =
            declared_doc.or_else(|| self.parser.is_some().then(|| doc::sniff(&body)).flatten());
        let bytes_in = body.len();
        let page = match (doc_type, self.parser.as_ref()) {
            (Some(mime), Some(parser)) => {
                // **切れたバイト列をパーサへ渡さない**。PDF の相互参照表も OOXML の
                // セントラルディレクトリも末尾にあるため、上限で切れた文書は必ず解析に失敗する。
                // 「解析失敗」ではなく「大きすぎる」と返す方が、モデルは次の手を打てる。
                if source_capped {
                    return Ok(Fetched::Observation(ToolOutcome::error(format!(
                        "HTTP {} | {}\n文書が取得上限 {} で切れているため解析しません\
                         （PDF/Office は末尾の索引が欠けると必ず失敗します）。\
                         分割された版か HTML 版を探してください。",
                        status.as_u16(),
                        target.url,
                        human_cap(cap)
                    ))));
                }
                match document_page(parser, ctx, &body, &target, mime).await {
                    Ok(page) => page,
                    Err(message) => {
                        return Ok(Fetched::Observation(ToolOutcome::error(format!(
                            "HTTP {} | {}\n{message}",
                            status.as_u16(),
                            target.url
                        ))))
                    }
                }
            }
            _ => text_page(body, content_type.as_deref(), &target).await?,
        };
        Ok(Fetched::Page(FetchedPage {
            page,
            url: target.url,
            status: status.as_u16(),
            content_type,
            source_capped,
            bytes_in,
        }))
    }
}

/// 取得結果に出典の番号を付ける（#891）。
///
/// 先頭に仮の印を書き、ループの台帳が社内文書・検索結果と同じ通し番号に置き換える
/// （検索で見つけた URL を取得したら、検索結果と同じ番号になる）。本文は取得先が制御できるので、
/// 仮の印の形の文字列は番号に化けないよう無害化する。
fn cited(page: &render::Page, url: &str, rendered: &str) -> ToolOutcome {
    let body = crate::cite::defuse(rendered);
    let Some(citation) = crate::tool::Citation::web(
        url,
        page.title.as_deref().unwrap_or(""),
        &excerpt(&page.body),
    ) else {
        return ToolOutcome::ok(body.into_owned());
    };
    let mut out = ToolOutcome::ok(format!("{} {body}", crate::cite::placeholder(0)));
    out.citations = vec![citation];
    out
}

/// 抜粋に取る文字数（引用側の上限より 1 字多く取り、切ったことが分かるようにする）。
const EXCERPT_CHARS: usize = 401;

/// 出典カードに出す抜粋（本文の先頭を地の文にしたもの。Markdown の行頭記号は落とす）。
///
/// 改行の無い巨大な本文（圧縮された HTML・1 段落の文書）でも、必要な字数しか写さない。
fn excerpt(markdown: &str) -> String {
    let mut out = String::new();
    let mut left = EXCERPT_CHARS;
    for line in markdown.lines() {
        let line = line
            .trim()
            .trim_start_matches(['#', '>', '*', '-', '|', ' ']);
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
            left -= 1;
        }
        let taken: String = line.chars().take(left).collect();
        left -= taken.chars().count();
        out.push_str(&taken);
        if left == 0 {
            break;
        }
    }
    out
}

/// PDF/Office を Docling でパースして本文へ落とす。
///
/// **URL ではなくバイト列**を渡す（`doc` モジュールの冒頭を参照。worker に取得させると
/// 宛先制限を迂回できてしまう）。
async fn document_page(
    parser: &Arc<dyn DocumentParser>,
    ctx: &AuthContext,
    body: &[u8],
    target: &FetchTarget,
    content_type: &str,
) -> Result<render::Page, String> {
    let file_name = file_name_of(&target.url);
    let parsed = doc::parse_to_markdown(parser, ctx, body, content_type, &file_name).await?;
    Ok(render::Page {
        title: parsed.title,
        byline: None,
        site_name: Some(target.host.clone()),
        published: None,
        body: parsed.markdown,
        kind: "document",
        extractor: if parsed.used_ocr {
            "docling+ocr"
        } else {
            "docling"
        },
        encoding: "binary".into(),
        clipped: false,
    })
}

/// テキスト応答（HTML / JSON / プレーン）を本文へ落とす。
///
/// HTML の抽出は DOM 構築を伴う CPU バウンド処理なので、**ランタイムをブロックしない**よう
/// `spawn_blocking` へ逃がす（敵対的な巨大 DOM で全 run のスケジューリングを止めない・PIT-23）。
async fn text_page(
    body: Vec<u8>,
    content_type: Option<&str>,
    target: &FetchTarget,
) -> Result<render::Page, ToolError> {
    let decoded = decode::decode(&body, content_type);
    let encoding = decoded.encoding.to_string();
    // Content-Type を返さないサーバでも HTML なら抽出へ回す（そうしないと生 HTML が流れる）。
    let as_html = is_html(content_type) || (content_type.is_none() && sniff_html(&decoded.text));
    if !as_html {
        return Ok(render::Page {
            title: None,
            byline: None,
            site_name: Some(target.host.clone()),
            published: None,
            body: decoded.text,
            kind: "text",
            extractor: "raw",
            encoding,
            clipped: false,
        });
    }
    let url = target.url.to_string();
    let host = target.host.clone();
    let article =
        tokio::task::spawn_blocking(move || extract::html_to_markdown(&decoded.text, &url))
            .await
            .map_err(|e| ToolError::Unavailable(format!("本文抽出に失敗しました: {e}")))?;
    Ok(render::Page {
        title: article.title,
        byline: article.byline,
        site_name: article.site_name.or(Some(host)),
        published: article.published,
        body: article.markdown,
        kind: "html",
        extractor: article.extractor,
        encoding,
        clipped: article.clipped,
    })
}

/// 取得上限を人が読む単位で表す（エラー文言用）。
fn human_cap(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MiB", bytes / (1024 * 1024))
    } else {
        format!("{} KiB", bytes / 1024)
    }
}

/// 応答ヘッダを文字列で取り出す（非 ASCII 等で読めなければ無視する）。
fn header(response: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}
