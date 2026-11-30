use std::path::Path;

use pulldown_cmark::{html, BlockQuoteKind, CodeBlockKind, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::csp::Policy;
use crate::embed;
use crate::urlpath::DocBase;
use std::ops::Range;

/// Markdown 中の改行位置を先にインデックス化し、バイトオフセットから 1 始まりの
/// 行番号を O(log n) で引く。コメント機能の `data-src-line`（file:line 解決の肝）で使う。
/// 末尾空白のトリム（`li` レンジは末尾の空行を含むため）に元ソースも保持する。
///
/// `base` は本文がファイルの何行目から始まるか（フロントマターで飛ばした行数）。
/// レンダリング結果の行番号は**ファイルの行**でなければならない——raw 表示（⌘R）や
/// 貼り付け先の `file:line` は元ファイルの行を指すため。
struct LineIndex<'a> {
    src: &'a str,
    starts: Vec<usize>,
    base: usize,
}

impl<'a> LineIndex<'a> {
    fn new(s: &'a str, base: usize) -> Self {
        let mut starts = vec![0usize];
        for (i, b) in s.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        Self { src: s, starts, base }
    }

    /// バイトオフセットを含む行の 1 始まり行番号（ファイル基準）。
    fn line(&self, offset: usize) -> usize {
        self.base + match self.starts.binary_search(&offset) {
            Ok(i) => i + 1,
            Err(i) => i,
        }
    }
}

/// ソース範囲から `data-src-line`（＋複数行なら `data-src-end-line`）属性文字列を作る。
/// 開きタグに差し込むと、JS が `closest('[data-src-line]')` で最寄りの行番号を読める。
/// 終了行はレンジ末尾の空白を除いた「最後の非空白バイト」で算出する。pulldown の
/// `Item`（リスト項目）レンジは末尾の空行を含み、素直に `end-1` を使うと end-line が
/// 1 行過剰になるため。段落・見出し等は末尾空白を含まないので影響しない。
fn src_attrs(idx: &LineIndex, range: &Range<usize>) -> String {
    let start = idx.line(range.start);
    let slice_end = range.end.min(idx.src.len());
    let slice = idx.src.get(range.start..slice_end).unwrap_or("");
    let trimmed = slice.trim_end();
    let end_off = if trimmed.is_empty() {
        range.start
    } else {
        range.start + trimmed.len() - 1
    };
    let end = idx.line(end_off);
    if end > start {
        format!(" data-src-line=\"{}\" data-src-end-line=\"{}\"", start, end)
    } else {
        format!(" data-src-line=\"{}\"", start)
    }
}

/// fence の情報文字列（``` の後ろに書かれた `rust` や `sh:install.sh`）を
/// `.code-wrapper` の属性として持たせる。選択コピー（common.js の selectionMarkdown）が
/// フェンスを組み直すのに読む。情報無しの fence と indented ブロックでは空になる。
///
/// `class="language-…"` では代用できない: hljs が後から自分の検出結果の class を足すので
/// 原文の言語と見分けが付かず、`lang:filename` のファイル名側は別 div へ分かれていて
/// 情報文字列に戻せない。
fn fence_attr(info: &str) -> String {
    let info = info.trim();
    if info.is_empty() {
        String::new()
    } else {
        format!(" data-fence=\"{}\"", attr_escape(info))
    }
}

pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // `<` を潰しておくと、inline <script> に値を埋めても `</script>` を形成できない。
            // U+2028/U+2029 は pre-ES2019 で行終端子扱いになり構文を壊すため合わせて潰す。
            '<' => out.push_str("\\u003c"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub const BASE_CSS: &str = include_str!("assets/css/base.css");
pub const HLJS_JS: &str = include_str!("assets/vendor/highlight.min.js");

/// `/__lib/` で配る同梱ライブラリ（名前, 中身）。配る側（`request.rs` の `serve_builtin_lib`）も
/// md の画面の meta が許すファイル（[`crate::csp::lib_files`]）もこの表から作るので、
/// 片方にだけ足して「配っているのに CSP で止まる」「許しているのに 404」にはならない。
pub const BUILTIN_LIBS: &[(&str, &str)] = &[
    ("mermaid.min.js", include_str!("assets/vendor/mermaid.min.js")),
    ("drawio-viewer.min.js", include_str!("assets/vendor/drawio-viewer.min.js")),
];

/// ページの `<head>` に inline する自前スクリプト。**この配列の順序が読み込み順**で、
/// モジュールを足すときはここに 1 行加えるだけでよい。
///
/// 順序に意味があるのは先頭の 2 つだけ:
///   - `keymap.js` … ショートカットの単一定義元。各モジュールが評価時に
///                   `MdKeymap.on()` でハンドラを差し込むので、いちばん先に置く。
///                   この中で `MdCommon` を触るのは全て呼び出し時なので、
///                   common.js より前でも問題ない。
///   - `common.js` … 共有ヘルパとオーバーレイ レジストリ。評価時に
///                   `MdCommon.registerOverlay` を呼ぶモジュールより前に置く。
/// 残りは互いに依存しない（初期化は DOMContentLoaded 後に走る）。
///
/// 起動スクリプト（`FOLDER_JS`）はここには含めない。あちらは `<head>` ではなく
/// 初期化スクリプトとして注入される。
///
/// 自前の各スクリプト（と `FOLDER_JS`・シェルの 3 本）は、先頭でトップのフレームでなければ
/// 何もせずに抜ける（`highlight.min.js` だけは同梱のライブラリで、`hljs` を定義するほかは
/// 呼ばれるまで何もしないので抜けない）。抜けないと、文書の iframe の中でアプリの部品
/// （キー操作・右クリックメニュー・コメントなど）が動き出す。
///
/// この抜け道は守りの 2 枚目で、1 枚目は移動の判定（`navigation::decide`）がサブフレームの
/// `/`（md の画面）を常に取り消すこと。md の画面がサブフレームに開かれることはまず無い。
/// いまこの抜け道が実際に効くのは、`.html` や md の本文の iframe が `.md` を指したときに出る
/// md の 1 枚ページ（`build_html`）を、文書の JS を ON にして開いた場合だけ。ヘッダの
/// `script-src` が緩むので、この列の script も動きうる。OFF ではヘッダの `script-src 'none'`
/// で何も動かない。
///
/// 引き換えに、iframe の中に開いた `.md` は色付けと図の無い素の HTML で出る（OFF のときは
/// この抜け道ではなく、`script-src 'none'` のせい）。
const PAGE_SCRIPTS: &[(&str, &str)] = &[
    ("keymap.js", include_str!("assets/js/keymap.js")),
    ("docguard.js", include_str!("assets/js/docguard.js")),
    ("common.js", include_str!("assets/js/common.js")),
    ("highlight.min.js", include_str!("assets/vendor/highlight.min.js")),
    ("search.js", include_str!("assets/js/search.js")),
    ("palette.js", include_str!("assets/js/palette.js")),
    ("toc.js", include_str!("assets/js/toc.js")),
    ("contextmenu.js", include_str!("assets/js/contextmenu.js")),
    ("autocopy.js", include_str!("assets/js/autocopy.js")),
    ("extmedia.js", include_str!("assets/js/extmedia.js")),
    ("viewmode.js", include_str!("assets/js/viewmode.js")),
    ("help.js", include_str!("assets/js/help.js")),
    ("keyscroll.js", include_str!("assets/js/keyscroll.js")),
    ("comment-host.js", include_str!("assets/js/comment-host.js")),
    ("comment.js", include_str!("assets/js/comment.js")),
];

pub const MD_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_GFM)
    .union(Options::ENABLE_WIKILINKS);

pub const FOLDER_JS: &str = include_str!("assets/js/folder.js");

/// タブ。`PAGE_SCRIPTS` ではなく `build_folder_html` の `<head>` へ差し込む。
/// タブバーはシェル（`#tabbar`）が居るページだけのもので、`build_html` で出す
/// 1 枚もの（md の直開き・`--html` ダンプ）には置き場所が無い。
const TABS_JS: &str = include_str!("assets/js/tabs.js");

/// 通知ベル（#32）。`TABS_JS` と同じ理由でシェル専用——ベルはタブバーの
/// アイコン帯（`#tabbar-icons`）に住むので、1 枚もの表示には置き場所が無い。
const NOTIFY_JS: &str = include_str!("assets/js/notify.js");

/// 設定タブ（#38）。入口の歯車がアイコン帯に住み、画面はタブの 1 枚として描くので、
/// `NOTIFY_JS` と同じくシェル専用。CSS はベルと同じく base.css に置く（ユーザーの
/// style.css が後から上書きできるように）。
const SETTINGS_JS: &str = include_str!("assets/js/settings.js");

/// シェル（`build_folder_html`）だけが `<head>` に足す 3 本。`PAGE_SCRIPTS` の後ろに続く。
const SHELL_SCRIPTS: &[(&str, &str)] = &[
    ("tabs.js", TABS_JS),
    ("notify.js", NOTIFY_JS),
    ("settings.js", SETTINGS_JS),
];

/// md の画面に inline する自前の script の中身を、全部。
///
/// CSP のハッシュ（[`crate::csp::script_hashes`]）はこの列から作り、タグもこの列からしか
/// 出さない。タグとハッシュを別々の列で持つと、script を足したときにハッシュが漏れて、
/// その script だけが黙って止まる。
pub fn inline_script_sources() -> impl Iterator<Item = &'static str> {
    PAGE_SCRIPTS.iter().chain(SHELL_SCRIPTS).map(|(_name, src)| *src)
}

fn script_tags(list: &[(&str, &str)]) -> String {
    list.iter().map(|(_name, src)| format!("<script>{}</script>\n", src)).collect()
}

const ICON_NOTE: &str = r##"<svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M0 8a8 8 0 1 1 16 0A8 8 0 0 1 0 8Zm8-6.5a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13ZM6.5 7.75A.75.75 0 0 1 7.25 7h1a.75.75 0 0 1 .75.75v2.75h.25a.75.75 0 0 1 0 1.5h-2a.75.75 0 0 1 0-1.5h.25v-2h-.25a.75.75 0 0 1-.75-.75ZM8 6a1 1 0 1 1 0-2 1 1 0 0 1 0 2Z"/></svg>"##;
const ICON_TIP: &str = r##"<svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M8 1.5c-2.363 0-4 1.69-4 3.75 0 .984.424 1.625.984 2.304l.214.253c.223.264.47.556.673.848.284.411.537.896.621 1.49a.75.75 0 0 1-1.484.211c-.04-.282-.163-.547-.37-.847a8.456 8.456 0 0 0-.542-.68c-.084-.1-.173-.205-.268-.32C3.201 7.75 2.5 6.766 2.5 5.25 2.5 2.31 4.863 0 8 0s5.5 2.31 5.5 5.25c0 1.516-.701 2.5-1.328 3.259-.095.115-.184.22-.268.319-.207.245-.383.453-.541.681-.208.3-.33.565-.37.847a.751.751 0 0 1-1.485-.212c.084-.593.337-1.078.621-1.489.203-.292.45-.584.673-.848.075-.088.147-.173.213-.253.561-.679.985-1.32.985-2.304 0-2.06-1.637-3.75-4-3.75ZM5.75 12h4.5a.75.75 0 0 1 0 1.5h-4.5a.75.75 0 0 1 0-1.5ZM6 15.25a.75.75 0 0 1 .75-.75h2.5a.75.75 0 0 1 0 1.5h-2.5a.75.75 0 0 1-.75-.75Z"/></svg>"##;
const ICON_IMPORTANT: &str = r##"<svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M0 1.75C0 .784.784 0 1.75 0h12.5C15.216 0 16 .784 16 1.75v9.5A1.75 1.75 0 0 1 14.25 13H8.06l-2.573 2.573A1.458 1.458 0 0 1 3 14.543V13H1.75A1.75 1.75 0 0 1 0 11.25Zm1.75-.25a.25.25 0 0 0-.25.25v9.5c0 .138.112.25.25.25h2a.75.75 0 0 1 .75.75v2.19l2.72-2.72a.749.749 0 0 1 .53-.22h6.5a.25.25 0 0 0 .25-.25v-9.5a.25.25 0 0 0-.25-.25Zm7 2.25v2.5a.75.75 0 0 1-1.5 0v-2.5a.75.75 0 0 1 1.5 0ZM9 9a1 1 0 1 1-2 0 1 1 0 0 1 2 0Z"/></svg>"##;
const ICON_WARNING: &str = r##"<svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M6.457 1.047c.659-1.234 2.427-1.234 3.086 0l6.082 11.378A1.75 1.75 0 0 1 14.082 15H1.918a1.75 1.75 0 0 1-1.543-2.575Zm1.763.707a.25.25 0 0 0-.44 0L1.698 13.132a.25.25 0 0 0 .22.368h12.164a.25.25 0 0 0 .22-.368Zm.53 3.996v2.5a.75.75 0 0 1-1.5 0v-2.5a.75.75 0 0 1 1.5 0ZM9 11a1 1 0 1 1-2 0 1 1 0 0 1 2 0Z"/></svg>"##;
const ICON_CAUTION: &str = r##"<svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M4.47.22A.749.749 0 0 1 5 0h6c.199 0 .389.079.53.22l4.25 4.25c.141.14.22.331.22.53v6a.749.749 0 0 1-.22.53l-4.25 4.25A.749.749 0 0 1 11 16H5a.749.749 0 0 1-.53-.22L.22 11.53A.749.749 0 0 1 0 11V5c0-.199.079-.389.22-.53Zm.84 1.28L1.5 5.31v5.38l3.81 3.81h5.38l3.81-3.81V5.31L10.69 1.5ZM8 4a.75.75 0 0 1 .75.75v3.5a.75.75 0 0 1-1.5 0v-3.5A.75.75 0 0 1 8 4Zm0 8a1 1 0 1 1 0-2 1 1 0 0 1 0 2Z"/></svg>"##;

fn alert_meta(kind: BlockQuoteKind) -> (&'static str, &'static str) {
    match kind {
        BlockQuoteKind::Note => ("Note", ICON_NOTE),
        BlockQuoteKind::Tip => ("Tip", ICON_TIP),
        BlockQuoteKind::Important => ("Important", ICON_IMPORTANT),
        BlockQuoteKind::Warning => ("Warning", ICON_WARNING),
        BlockQuoteKind::Caution => ("Caution", ICON_CAUTION),
    }
}

pub fn render_body(markdown: &str) -> String {
    render_body_in(markdown, None, 0)
}

/// `base` は相対パスの解決基準（描画中の md ファイルがある場所と配信ルート）。
/// 単独行ファイルリンクのコード埋め込みと、`src` / `href` の URL 書き換えの両方に使う。
/// None なら展開も書き換えもしない（素の `render_body` / 単体テスト経路）。
/// `line_offset` は本文の前に飛ばした行数（フロントマター）。`data-src-line` を
/// ファイルの行番号に揃えるために足す（`body_line_offset` で求める）。
pub fn render_body_in(markdown: &str, base: Option<&DocBase>, line_offset: usize) -> String {
    let idx = LineIndex::new(markdown, line_offset);
    let parser = Parser::new_ext(markdown, MD_OPTIONS).into_offset_iter();
    // 裸 URL のリンク化を transform_events の前に一段挟む。
    let linkified = linkify_bare_urls(parser);
    let mut events = transform_events(linkified.into_iter(), &idx, base.map(|b| b.dir));
    // URL の書き換えは transform_events の**後**。埋め込み（embed）はリンクの
    // dest を実ファイルのパスとして読むので、先に書き換えると展開が壊れる。
    if let Some(b) = base {
        rewrite_urls(&mut events, b);
    }
    let mut body = String::new();
    html::push_html(&mut body, events.into_iter());
    // 外部の読み込みを止めているときは、外部の画像などを「開く」リンクに置き換える。
    // 描き終えた HTML に掛けるのは、複数行にまたがる生 HTML の `<picture>` などを 1 個に
    // まとめるため（理由は extmedia.rs の冒頭）。
    if let Some(b) = base {
        if !b.policy.trusted {
            if let Some(replaced) = crate::extmedia::replace_external(&body) {
                body = replaced;
            }
        }
    }
    body
}

/// 本文中の相対 `src` / `href` を、描画中のファイルの場所を基準にした URL へ畳む。
///
/// これをやらないと、ブラウザは document base（ページの URL は常に root）を
/// 基準に解決してしまい、`docs/a.md` の `![](fig.png)` が root 直下の `/fig.png` を
/// 引きに行って 404 になる。JS 側で後から直すこともできるが、Rust 側でやれば
/// `md --html` のダンプと実際の表示が同じ HTML になる。
fn rewrite_urls(events: &mut [Event<'_>], base: &DocBase) {
    for ev in events.iter_mut() {
        match ev {
            Event::Start(Tag::Image { dest_url, .. }) | Event::Start(Tag::Link { dest_url, .. }) => {
                if let Some(url) = base.resolve_url(dest_url) {
                    *dest_url = CowStr::from(url);
                }
            }
            // md 中の生 HTML（`<img width=...>` や `<video>`）も同じ理屈で壊れる。
            // transform_events が自前で組んだ HTML には src / href が無いので、
            // 出力側を一括で舐めても誤爆しない。
            Event::Html(raw) | Event::InlineHtml(raw) => {
                if let Some(html) = rewrite_html_attrs(raw, base) {
                    *raw = CowStr::from(html);
                }
            }
            _ => {}
        }
    }
}

/// 生 HTML の `src` / `href` / `poster` / `srcset` 属性値だけを書き換える。書き換えが無ければ None。
/// HTML を丸ごと構文解析はせず、「空白 + 属性名 + `=` + クォート」の並びだけを見る。
/// `srcset` は候補（`a.png 1x, b.png 2x`）ごとに URL だけを畳む。
fn rewrite_html_attrs(src: &str, base: &DocBase) -> Option<String> {
    const ATTRS: [&str; 4] = ["src", "href", "poster", "srcset"];
    let bytes = src.as_bytes();
    let mut out = String::new();
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        let name = &src[i + 1..j];
        i = j.max(i + 1);
        if !ATTRS.iter().any(|a| name.eq_ignore_ascii_case(a)) {
            continue;
        }
        let mut k = j;
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if k >= bytes.len() || bytes[k] != b'=' {
            continue;
        }
        k += 1;
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        if k >= bytes.len() || (bytes[k] != b'"' && bytes[k] != b'\'') {
            continue;
        }
        let quote = bytes[k] as char;
        let value_start = k + 1;
        let Some(rel_end) = src[value_start..].find(quote) else { break };
        let value_end = value_start + rel_end;
        let value = &src[value_start..value_end];
        let resolved = if name.eq_ignore_ascii_case("srcset") {
            resolve_srcset(value, base)
        } else {
            base.resolve_url(value)
        };
        if let Some(url) = resolved {
            out.push_str(&src[copied..value_start]);
            out.push_str(&url);
            copied = value_end;
        }
        i = value_end + 1;
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&src[copied..]);
    Some(out)
}

/// `srcset` の各候補の URL を [`DocBase::resolve_url`] で畳む。1 つも畳まなければ None。
fn resolve_srcset(value: &str, base: &DocBase) -> Option<String> {
    let mut changed = false;
    let parts: Vec<String> = crate::extmedia::srcset_candidates(value)
        .into_iter()
        .map(|(url, candidate)| match base.resolve_url(url) {
            Some(resolved) => {
                changed = true;
                format!("{resolved}{}", &candidate[url.len()..])
            }
            None => candidate.to_string(),
        })
        .collect();
    changed.then(|| parts.join(", "))
}

/// fence 直後の Text イベントを CodeBlock の End まで集めて生テキストを返す。
/// mermaid / drawio / filename 付きコードブロックで共通して使う。
fn collect_code_text<'a, I: Iterator<Item = (Event<'a>, Range<usize>)>>(
    iter: &mut std::iter::Peekable<I>,
) -> String {
    let mut content = String::new();
    for (next, _) in iter.by_ref() {
        match next {
            Event::Text(t) => content.push_str(&t),
            Event::End(TagEnd::CodeBlock) => break,
            _ => {}
        }
    }
    content
}

/// 生 HTML ブロック（`<details>` / `<summary>` など）の開きタグに data-src-line を差し込む。
/// pulldown はインライン HTML を Event::Html で素通しするため、アコーディオンのトグルは
/// そのままだとコメント対象にならない。チャンク内の各開きタグの位置から行番号を算出して注入する。
///
/// `<details><summary>…` のように 1 行に並んだら、2 つ目から `data-src-nth` も足す
/// （属性の意味は request.rs の `inject_src_lines` と同じ）。数えるのはこのチャンクの中の
/// details / summary だけ——pulldown は生 HTML ブロックを行ごとのチャンクで渡すので、
/// 1 行がチャンクをまたぐことはない。
///
/// md が自分で出す要素は数えない。`- <details>…` と書くと、外側の li と details が
/// どちらも「その行の 1 番目」になり、details に付けたコメントの錨が li に落ちる。
/// 数えるには md 側の開きタグも同じ行の勘定に入れる必要があり、ここだけでは足りない。
fn inject_html_src_line(html: &str, base: usize, idx: &LineIndex<'_>) -> String {
    let mut out = String::with_capacity(html.len() + 32);
    let mut rest = html;
    let mut consumed = 0usize; // 元 html から消費したバイト数（行番号算出の起点）
    let mut nth_line = 0usize;
    let mut nth = 0usize;
    loop {
        let d = rest.find("<details");
        let s = rest.find("<summary");
        let next = match (d, s) {
            (None, None) => None,
            (Some(a), None) => Some((a, "<details".len())),
            (None, Some(b)) => Some((b, "<summary".len())),
            (Some(a), Some(b)) => {
                if a <= b {
                    Some((a, "<details".len()))
                } else {
                    Some((b, "<summary".len()))
                }
            }
        };
        match next {
            None => {
                out.push_str(rest);
                break;
            }
            Some((pos, taglen)) => {
                let after_tag = pos + taglen;
                // 開きタグと確定できる場合（次が区切り文字）だけ注入する。
                let delim_ok = rest[after_tag..]
                    .chars()
                    .next()
                    .map_or(false, |c| matches!(c, ' ' | '>' | '\t' | '\n' | '\r' | '/'));
                out.push_str(&rest[..after_tag]);
                if delim_ok {
                    let line = idx.line(base + consumed + pos);
                    out.push_str(&format!(" data-src-line=\"{}\"", line));
                    if nth_line == line {
                        nth += 1;
                        out.push_str(&format!(" data-src-nth=\"{}\"", nth));
                    } else {
                        nth_line = line;
                        nth = 1;
                    }
                }
                consumed += after_tag;
                rest = &rest[after_tag..];
            }
        }
    }
    out
}

/// alert 引用の class 名。pulldown の既定出力（`class="markdown-alert-note"` 等）に合わせる。
fn alert_class(kind: BlockQuoteKind) -> &'static str {
    match kind {
        BlockQuoteKind::Note => "markdown-alert-note",
        BlockQuoteKind::Tip => "markdown-alert-tip",
        BlockQuoteKind::Important => "markdown-alert-important",
        BlockQuoteKind::Warning => "markdown-alert-warning",
        BlockQuoteKind::Caution => "markdown-alert-caution",
    }
}

/// 裸 URL のリンク化で認識するスキーム。`www.` 始まりや裸のメールアドレスは
/// 誤検知が増えるだけなので対象にしない。
const URL_SCHEMES: [&str; 2] = ["https://", "http://"];

/// 裸の `http(s)://` URL をリンクのイベント列へ分割する（GFM の autolink literals 相当）。
/// pulldown-cmark にはこの拡張のフラグが無いので、`Event::Text` を自前で加工する。
/// コードブロック・リンク・画像の中では何もしない（二重リンクや alt 属性の破壊になる）。
fn linkify_bare_urls<'a, I: Iterator<Item = (Event<'a>, Range<usize>)>>(
    parser: I,
) -> Vec<(Event<'a>, Range<usize>)> {
    let mut out: Vec<(Event<'a>, Range<usize>)> = Vec::new();
    // リンク化を止める文脈の深さ。画像の中にリンクが入るなど入れ子があり得るので数で持つ。
    let mut skip_depth = 0usize;
    // 連続する Text をためる。pulldown は強調にならなかった `_` や `*` の位置でも
    // Text を切るので（`…/Foo_(bar)` が 3 イベントになる）、連結してから走査する。
    // HTML 出力上、隣り合う Text をひとつにまとめても結果は変わらない。
    let mut pending: Option<(String, Range<usize>)> = None;
    for (ev, range) in parser {
        let is_plain_text = matches!(ev, Event::Text(_)) && skip_depth == 0;
        if is_plain_text {
            let Event::Text(t) = &ev else { unreachable!() };
            match &mut pending {
                Some((buf, _)) => buf.push_str(t),
                None => pending = Some((t.to_string(), range)),
            }
            continue;
        }
        flush_linkified(&mut out, pending.take());
        match &ev {
            Event::Start(Tag::CodeBlock(_))
            | Event::Start(Tag::Link { .. })
            | Event::Start(Tag::Image { .. }) => skip_depth += 1,
            Event::End(TagEnd::CodeBlock)
            | Event::End(TagEnd::Link)
            | Event::End(TagEnd::Image) => skip_depth = skip_depth.saturating_sub(1),
            _ => {}
        }
        // インラインコード（Event::Code）と生 HTML は Text ではないので素通りする。
        out.push((ev, range));
    }
    flush_linkified(&mut out, pending.take());
    out
}

/// ためた Text を裸 URL で分割して吐く。分割した各イベントには元 Text のレンジを
/// 複製して付ける。transform_events がレンジを使うのはブロック要素の data-src-line
/// だけなので実害は無い。
fn flush_linkified<'a>(
    out: &mut Vec<(Event<'a>, Range<usize>)>,
    pending: Option<(String, Range<usize>)>,
) {
    let Some((text, range)) = pending else { return };
    let spans = if text.contains("http") { find_bare_urls(&text) } else { Vec::new() };
    if spans.is_empty() {
        out.push((Event::Text(text.into()), range));
        return;
    }
    let mut cursor = 0usize;
    for span in spans {
        if span.start > cursor {
            out.push((Event::Text(text[cursor..span.start].to_string().into()), range.clone()));
        }
        let url = &text[span.clone()];
        out.push((
            Event::Start(Tag::Link {
                link_type: LinkType::Autolink,
                dest_url: url.to_string().into(),
                title: "".into(),
                id: "".into(),
            }),
            range.clone(),
        ));
        out.push((Event::Text(url.to_string().into()), range.clone()));
        out.push((Event::End(TagEnd::Link), range.clone()));
        cursor = span.end;
    }
    if cursor < text.len() {
        out.push((Event::Text(text[cursor..].to_string().into()), range.clone()));
    }
}

/// `text` の中の裸 URL の範囲（バイト）を前から順に返す。
fn find_bare_urls(text: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut i = 0usize;
    while i < text.len() {
        if !text.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let rest = &text[i..];
        let Some(scheme) = URL_SCHEMES.iter().find(|s| rest.starts_with(**s)) else {
            i += 1;
            continue;
        };
        let body_start = i + scheme.len();
        if !start_allowed(text, i) {
            i = body_start;
            continue;
        }
        // 空白・山カッコ・非 ASCII 文字で URL を打ち切る。非 ASCII で切るのは、日本語の
        // 地の文に URL を直接埋めても「を参照」まで飲み込まないようにするため。山カッコで
        // 切るのは `&lt;` `&gt;` を URL に含めないため（実体参照は pulldown が復号済みで、
        // ここに届く時点では生の `<` `>` になっている）。
        let mut end = body_start;
        for (off, c) in text[body_start..].char_indices() {
            if c.is_whitespace() || !c.is_ascii() || c == '<' || c == '>' {
                break;
            }
            end = body_start + off + c.len_utf8();
        }
        let url = trim_url_end(&text[i..end]);
        if url.len() <= scheme.len() {
            i = body_start;
            continue;
        }
        out.push(i..i + url.len());
        i += url.len();
    }
    out
}

/// URL を始めてよい位置か。GFM の規定（行頭・空白・`*` `_` `~` `(`）に加えて、
/// 非 ASCII 文字の直後も許す。「詳細はhttps://example.com/aを参照」のように
/// スペース無しで書かれる日本語の文書でリンクになるようにするため。
fn start_allowed(text: &str, i: usize) -> bool {
    match text[..i].chars().next_back() {
        None => true,
        Some(c) => c.is_whitespace() || matches!(c, '*' | '_' | '~' | '(') || !c.is_ascii(),
    }
}

/// URL の末尾から、URL に含めるべきでない文字を剥がす。
fn trim_url_end(url: &str) -> &str {
    const TRAILING: [char; 11] = ['?', '!', '.', ',', ':', ';', '*', '_', '~', '\'', '"'];
    let mut end = url.len();
    loop {
        let before = end;
        let s = &url[..end];
        end -= s.len() - s.trim_end_matches(TRAILING).len();
        // 括弧は対応を取る。`(https://example.com/a)` の閉じ括弧は外し、
        // `https://ja.wikipedia.org/wiki/Foo_(bar)` の閉じ括弧は残す。
        while url[..end].ends_with(')') {
            let s = &url[..end];
            if s.matches(')').count() <= s.matches('(').count() {
                break;
            }
            end -= 1;
        }
        if end == before {
            return &url[..end];
        }
    }
}

fn transform_events<'a, I: Iterator<Item = (Event<'a>, Range<usize>)>>(
    parser: I,
    idx: &LineIndex<'_>,
    base_dir: Option<&Path>,
) -> Vec<Event<'a>> {
    let mut out: Vec<Event<'a>> = Vec::new();
    let mut iter = parser.peekable();
    // 開いたコードブロックを code-wrapper div で包んだかどうか。End(CodeBlock) で
    // 閉じ div を出すべきか判定する（mermaid/drawio/filename は End を自前で消費するので
    // ここには来ない。来るのは素の fenced / indented ブロックだけ）。
    let mut code_wrap_open = false;
    while let Some((ev, range)) = iter.next() {
        match ev {
            // 各ユニットの開きタグを自前生成し、コメント用の data-src-line を注入する。
            // 中身のインラインイベントと End はそのまま流れ、push_html が閉じタグを出す。
            // 注: 見出しの id/classes/attrs は破棄している。現状 MD_OPTIONS に
            // ENABLE_HEADING_ATTRIBUTES が無く pulldown も id を出さないので実害は無いが、
            // その拡張を有効化する場合は `{#id .class}` やアンカー id がここで落ちる点に注意。
            Event::Start(Tag::Heading { level, .. }) => {
                out.push(Event::Html(format!("<{}{}>", level, src_attrs(idx, &range)).into()));
            }
            // 段落は End までいったんバッファする。中身が「単独のファイルリンク」
            // だけなら、そのファイルの中身を展開したコード埋め込みに置き換える
            // （GitHub のパーマリンク埋め込みのローカル版）。段落は入れ子にならない
            // ので、次に来る End(Paragraph) が対になる。
            Event::Start(Tag::Paragraph) => {
                let mut buf: Vec<Event<'a>> = Vec::new();
                for (next, _) in iter.by_ref() {
                    if matches!(next, Event::End(TagEnd::Paragraph)) {
                        break;
                    }
                    buf.push(next);
                }
                let attrs = src_attrs(idx, &range);
                // 折りたたみ id 用の一意な番号として段落の開始行を使う（1 行に 2 つの段落は無い）。
                let uid = idx.line(range.start);
                match base_dir.and_then(|dir| embed::try_embed(dir, &buf, &attrs, uid)) {
                    Some(html) => out.push(Event::Html(html.into())),
                    None => {
                        out.push(Event::Html(format!("<p{}>", attrs).into()));
                        out.extend(buf);
                        out.push(Event::End(TagEnd::Paragraph));
                    }
                }
            }
            Event::Start(Tag::Item) => {
                out.push(Event::Html(format!("<li{}>", src_attrs(idx, &range)).into()));
            }
            Event::Start(Tag::BlockQuote(kind)) => {
                let attrs = src_attrs(idx, &range);
                match kind {
                    Some(k) => {
                        out.push(Event::Html(
                            format!("<blockquote class=\"{}\"{}>\n", alert_class(k), attrs).into(),
                        ));
                        let (label, icon) = alert_meta(k);
                        out.push(Event::Html(
                            format!(
                                "<div class=\"markdown-alert-title\">{}<span>{}</span></div>",
                                icon, label
                            )
                            .into(),
                        ));
                    }
                    None => {
                        out.push(Event::Html(format!("<blockquote{}>\n", attrs).into()));
                    }
                }
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let info_str = info.to_string();
                let mut parts = info_str.splitn(2, ':');
                let lang = parts.next().unwrap_or("").trim().to_string();
                let filename = parts.next().map(|s| s.trim().to_string());
                let attrs = src_attrs(idx, &range);

                if lang == "mermaid" {
                    let content = collect_code_text(&mut iter);
                    let html = format!(
                        "<pre class=\"mermaid\"{}>{}</pre>",
                        attrs,
                        html_escape(&content)
                    );
                    out.push(Event::Html(html.into()));
                    continue;
                }

                if lang == "drawio" {
                    let content = collect_code_text(&mut iter);
                    let config = format!(
                        r##"{{"highlight":"#0066cc","nav":true,"resize":true,"lightbox":true,"toolbar":"lightbox","xml":{}}}"##,
                        json_string(content.trim())
                    );
                    let html = format!(
                        "<div class=\"drawio-wrap\"{}><div class=\"mxgraph\" data-mxgraph=\"{}\"></div></div>",
                        attrs,
                        attr_escape(&config)
                    );
                    out.push(Event::Html(html.into()));
                    continue;
                }

                if let Some(fname) = filename.filter(|s| !s.is_empty()) {
                    let content = collect_code_text(&mut iter);
                    let lang_class = if lang.is_empty() {
                        String::new()
                    } else {
                        // 属性値なので attr_escape（" もエスケープ）を使う。
                        format!(" class=\"language-{}\"", attr_escape(&lang))
                    };
                    let html = format!(
                        "<div class=\"code-wrapper has-filename\"{}{}><div class=\"code-filename\">{}</div><pre><code{}>{}</code></pre></div>",
                        attrs,
                        fence_attr(&info_str),
                        html_escape(&fname),
                        lang_class,
                        html_escape(&content)
                    );
                    out.push(Event::Html(html.into()));
                    continue;
                }

                // 素の fenced ブロック: pulldown の <pre><code> を code-wrapper で包み、
                // ブロック単位でコメントできるよう外枠に data-src-line を振る。
                out.push(Event::Html(
                    format!(
                        "<div class=\"code-wrapper\"{}{}>",
                        attrs,
                        fence_attr(&info_str)
                    )
                    .into(),
                ));
                out.push(Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))));
                code_wrap_open = true;
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                out.push(Event::Html(
                    format!("<div class=\"code-wrapper\"{}>", src_attrs(idx, &range)).into(),
                ));
                out.push(Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)));
                code_wrap_open = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                out.push(Event::End(TagEnd::CodeBlock));
                if code_wrap_open {
                    out.push(Event::Html("</div>".into()));
                    code_wrap_open = false;
                }
            }
            // テーブルは読み幅(720px)を飛び出して広く使えるよう、スクロール用の
            // ラッパー div で囲む。長い file:line などがはみ出しても本文ごとでは
            // なく表の中だけ横スクロールになる。
            //
            // 行番号(data-src-line)はラッパー div に付け、テーブル全体を 1 ユニットとして
            // コメント対象にする（コードブロックと同じブロック単位の割り切り）。
            // `Start(TableHead)`/`Start(TableRow)` を自前 HTML に置換すると push_html の
            // テーブル状態機械（table_state / table_cell_index）が更新されず、本文セルの
            // アライメント消失・2 つ目以降のテーブルでヘッダが <td> 化する回帰が出るため、
            // 行/セルの Start は一切いじらず pulldown にそのまま描かせる。
            Event::Start(Tag::Table(align)) => {
                out.push(Event::Html(
                    format!("<div class=\"table-wrap\"{}>", src_attrs(idx, &range)).into(),
                ));
                out.push(Event::Start(Tag::Table(align)));
            }
            Event::End(TagEnd::Table) => {
                out.push(Event::End(TagEnd::Table));
                out.push(Event::Html("</div>".into()));
            }
            // 生 HTML ブロック。details / summary が含まれていればトグルをコメント可能にする。
            Event::Html(html) => {
                if html.contains("<details") || html.contains("<summary") {
                    out.push(Event::Html(inject_html_src_line(&html, range.start, idx).into()));
                } else {
                    out.push(Event::Html(html));
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// テーマの層を入れる `<style>`。id はページ側が差し替えるとき（`MdSettings.applyTheme`）に
/// 掴むためのもので、[`swap_theme_style`] も同じ綴りを探す。
fn theme_style(theme_css: &str) -> String {
    format!(r#"<style id="md-theme">{theme_css}</style>"#)
}

/// 組み立て済みのページの中のテーマの層を `old` から `new` へ差し替える。
/// 見つからなければそのまま返す（差し替えられないページを壊すより、古い層のまま出す）。
pub fn swap_theme_style(page: &str, old: &str, new: &str) -> String {
    page.replacen(&theme_style(old), &theme_style(new), 1)
}

/// 共通の `<head>` 中身を組み立てる。CSP の meta、base/theme/custom の CSS と、
/// `PAGE_SCRIPTS` の各モジュールを inline する。
/// `extra_head` は呼び出し側で追加したい追記（シェルの 3 本）を末尾に差し込む。
///
/// CSP の meta は `<meta charset>` の直後に置く。meta はそれより後ろにしか効かないので、
/// 最初の `<script>` より前でなければならない。md の本文の `<link>` と `@import`・
/// `@font-face` は、これとは別に docguard.js が差し込む前に落としている。
fn head(title: &str, theme_css: &str, custom_css: &str, extra_head: &str, policy: &Policy, lib_origin: &str) -> String {
    format!(
        r#"<meta charset="utf-8">
{csp}
<title>{title}</title>
<style>{base_css}</style>
{theme_style}
<style>{custom_css}</style>
{scripts}{extra_head}"#,
        csp = crate::csp::meta(policy, lib_origin),
        title = html_escape(title),
        base_css = BASE_CSS,
        theme_style = theme_style(theme_css),
        custom_css = custom_css,
        scripts = script_tags(PAGE_SCRIPTS),
        extra_head = extra_head,
    )
}

/// `body_class` は `.markdown-body` に足す追加クラス（空文字なら無し）。
/// ソース表示は `"source-page"` を渡して 720px 中央制約を外し全幅にする。
///
/// `policy` と `lib_origin` は CSP の meta のため（[`crate::csp::meta`]）。
pub fn build_html(
    body: &str,
    title: &str,
    theme_css: &str,
    custom_css: &str,
    body_class: &str,
    policy: &Policy,
    lib_origin: &str,
) -> String {
    let class_attr = if body_class.is_empty() {
        "markdown-body".to_string()
    } else {
        format!("markdown-body {}", body_class)
    };
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
{head}
</head>
<body>
<article class="{class_attr}">
{body}
</article>
</body>
</html>"#,
        head = head(title, theme_css, custom_css, "", policy, lib_origin),
        class_attr = class_attr,
        body = body,
    )
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn attr_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn parse_frontmatter(s: &str) -> (Vec<(String, String)>, &str) {
    let after_open = if s.starts_with("---\r\n") {
        &s[5..]
    } else if s.starts_with("---\n") {
        &s[4..]
    } else {
        return (Vec::new(), s);
    };

    let close_pos = after_open.find("\n---\r\n")
        .map(|i| (i, i + 6))
        .or_else(|| after_open.find("\n---\n").map(|i| (i, i + 5)))
        .or_else(|| {
            after_open.strip_suffix("\n---").map(|_| {
                let i = after_open.len() - 4;
                (i, after_open.len())
            })
        });

    let (fm_end, body_start) = match close_pos {
        Some(v) => v,
        None => return (Vec::new(), s),
    };

    let fm_content = &after_open[..fm_end];
    let body = &after_open[body_start..];

    let pairs: Vec<(String, String)> = fm_content
        .lines()
        .filter_map(|line| {
            let colon = line.find(':')?;
            let key = line[..colon].trim().to_string();
            let val = line[colon + 1..].trim().to_string();
            if key.is_empty() { None } else { Some((key, val)) }
        })
        .collect();

    (pairs, body)
}

/// `parse_frontmatter` が返した本文が、元ファイルの何行目から始まるか（0 なら 1 行目）。
/// `body` は `src` の末尾スライスであること（前半の改行数がそのまま飛ばした行数になる）。
/// 引数を逆に渡すと減算がアンダーフローするので、前提をアサートで見えるようにしておく。
pub fn body_line_offset(src: &str, body: &str) -> usize {
    debug_assert!(body.len() <= src.len(), "body は src の末尾スライスであること");
    let skipped = src.len().saturating_sub(body.len());
    src.as_bytes()[..skipped].iter().filter(|&&b| b == b'\n').count()
}

/// `lines` はフロントマターが占めるファイルの行数（`body_line_offset` の値）。
/// ブロック全体を 1 コメント単位にするため `data-src-line`（1 行目〜）を振る。
/// これが無いと、raw 表示でフロントマターの行に付けたコメントがプレビューで錨を失う
/// （本文側に対応するユニットが 1 つも無くなるため）。0 なら属性を出さない。
pub fn render_frontmatter_html(pairs: &[(String, String)], lines: usize) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let mut rows = String::new();
    for (k, v) in pairs {
        rows.push_str(&format!(
            r#"<div class="fm-row"><span class="fm-key">{}</span><span class="fm-val">{}</span></div>"#,
            html_escape(k),
            html_escape(v)
        ));
    }
    let attrs = match lines {
        0 => String::new(),
        1 => r#" data-src-line="1""#.to_string(),
        n => format!(r#" data-src-line="1" data-src-end-line="{}""#, n),
    };
    format!(r#"<div class="frontmatter"{}>{}</div>"#, attrs, rows)
}

/// md の画面（シェル）。起動時に開くタブ（`INITIAL_FILES`）はここには焼かない。
/// [`crate::app_config::AppConfig::page_globals`] が初期化スクリプトで渡す。
///
/// Why not ここで inline の script にする: 中身が起動のたびに変わるので、CSP のハッシュを
/// 定数にできない。
pub fn build_folder_html(
    title: &str,
    theme_css: &str,
    custom_css: &str,
    policy: &Policy,
    lib_origin: &str,
) -> String {
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
{head}
</head>
<body class="folder-mode">
<div class="folder-layout">
  <div id="sidebar-col">
    <div id="sidebar-header">
      <button id="root-back" class="sb-icon" type="button" title="戻る" aria-label="戻る">‹</button>
      <button id="root-forward" class="sb-icon" type="button" title="進む" aria-label="進む">›</button>
      <button id="root-name" class="sb-name" type="button" title="親フォルダへ"></button>
      <button id="tree-reload" class="sb-icon" type="button" title="ツリーを読み込み直す" aria-label="ツリーを読み込み直す">↻</button>
      <button id="root-star" class="sb-icon" type="button" title="Quick Access に入れる" aria-label="Quick Access に入れる">☆</button>
    </div>
    <div id="sidebar" tabindex="-1"></div>
    <div id="quick-access">
      <div id="quick-access-title">Quick Access</div>
      <div id="quick-access-list"></div>
    </div>
  </div>
  <div id="resizer"></div>
  <div id="main-col">
    <div id="tabbar">
      <div id="tabbar-tabs"></div>
      <div id="tabbar-icons"></div>
    </div>
    <div id="origin-band" hidden></div>
    <div id="preview-pane" tabindex="-1"><div class="markdown-body"></div></div>
  </div>
</div>
</body>
</html>"#,
        head = head(title, theme_css, custom_css, &script_tags(SHELL_SCRIPTS), policy, lib_origin),
    )
}

/// 転送されてきたファイル（#31）をページへ渡すスクリプト。`ids` は識別子（絶対パス）で、
/// 先頭が表示される。空なら空文字を返すので、呼び出し側は `evaluate_script` ごと省ける。
///
/// `main.rs` ではなくここに置くのは、バイナリ側は `cargo test` から叩けないため。
/// パスに `"` や `\` が入っていても壊れないことは、ここのユニットテストが守る。
pub fn open_files_script(ids: &[String]) -> String {
    if ids.is_empty() {
        return String::new();
    }
    let list = ids.iter().map(|s| json_string(s)).collect::<Vec<_>>().join(",");
    format!("window.MdOpenFiles && window.MdOpenFiles([{}]);", list)
}

/// 届いた通知の全件をページへ渡すスクリプト（#32）。
///
/// **渡すのはいつも全件。** 増えたぶんだけを送ると「どこまで送ったか」を Rust 側と
/// ページの両方が覚えることになり、ずれたときに気づく手段が無い。上限は 100 件なので
/// 全件でも短い。
///
/// Why not 空なら空文字を返す（`open_files_script` と同じ形にする）: あちらは
/// 「開け」という命令なので 0 件なら何もしなくてよいが、こちらは**状態の写し**である。
/// 空を渡せないと、最後の 1 件が消えたときにページが古い一覧を出したままになる。
///
/// 並びはベルに見せる順（未読が先、#79）にしてから渡す。ページは渡された順に描くだけ。
pub fn notifications_script(list: &[crate::notifications::Entry]) -> String {
    let items = crate::notifications::display_order(list)
        .into_iter()
        .map(|e| {
            format!(
                "{{path:{},at:{},read:{},origin:{}}}",
                json_string(&e.path),
                e.at,
                e.read,
                e.origin.to_json()
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("window.MdNotify && window.MdNotify.push([{}]);", items)
}

/// 送り手の名乗り（#68）を、これから開く識別子に結び付けるスクリプト。
/// [`open_files_script`] より**先に**流すこと——タブは開いた瞬間に名前を決めるので、
/// 後から渡すと一瞬 `stdin.md` と出てから書き換わる。名乗りが無ければ空文字。
pub fn origins_script(ids: &[String], origin: &crate::origin::Origin) -> String {
    if ids.is_empty() || origin.is_empty() {
        return String::new();
    }
    let list = ids.iter().map(|s| json_string(s)).collect::<Vec<_>>().join(",");
    format!(
        "window.MdCommon && MdCommon.setOrigin && MdCommon.setOrigin([{}], {});",
        list,
        origin.to_json()
    )
}

/// ツリーの頂点が動いたことをページへ伝えるスクリプト（#34）。
///
/// `MD_ROOT_DIR` は起動スクリプトで 1 回きり入るので、実行中に root が動く経路は
/// これしかない。`open_files_script` と同じく、パスのエスケープをここで済ませる。
pub fn set_root_script(root: &std::path::Path) -> String {
    format!(
        "window.MdSetRoot && window.MdSetRoot({});",
        json_string(&root.to_string_lossy())
    )
}

/// root を動かせなかったことをページへ伝えるスクリプト（#35）。
///
/// **黙って終わらせないために要る。** Quick Access は消えた行を台帳に残す
/// （起動のたびに存在確認をしないため）ので、押したときに理由を出せるのは
/// ここだけである。#34 の「ここを root にする」も同じ口に乗る。
///
/// 渡すのは**ページが送ってきた識別子**。正規化できなかったものを知らせるので、
/// こちらに正規化済みのパスは無い。
pub fn root_failed_script(id: &str) -> String {
    format!("window.MdRootFailed && window.MdRootFailed({});", json_string(id))
}

/// ページにトーストを出すスクリプト。アプリの操作の結果を知らせる（「デフォルトアプリで開く」を
/// 断って Finder で表示したときの理由など）。
pub fn toast_script(msg: &str) -> String {
    format!("window.MdCommon && MdCommon.toast && MdCommon.toast({});", json_string(msg))
}

/// 設定タブ（#38）に映す状態。持ち主は Rust 側の `settings` で、ページは写しを
/// 受けて描くだけ（ベルの一覧と同じ形）。
pub struct SettingsView<'a> {
    /// `settings` に書いてあるテーマ名。一覧に無い名前のこともある（手で書いた・
    /// ユーザーテーマを消した）。そのときページは「無い」と添える。
    pub theme: &'a str,
    /// 並べるテーマ。
    pub themes: &'a [crate::theme::Choice],
    /// 保存してある窓の初期サイズ。`None` は既定のまま。
    pub window_size: Option<(u32, u32)>,
    /// `settings` に保存してある「文書を信頼する」。⌘Q で終了して開き直したときに効く値。
    pub saved_policy: crate::csp::Policy,
    /// いま効いている CSP（起動時に決めたもの）。
    ///
    /// Why not 保存した値だけを渡す: 切り替えは ⌘Q の後から効くので、OFF にした直後も
    /// 文書の JS は動いたままである。画面が保存した値だけを見て「OFF」と出すと、止まったと
    /// 思わせてしまう（安全にかかわるのはこちらの向き）。
    pub effective_policy: crate::csp::Policy,
    /// `settings` に保存してある ⌃Tab の順（#54）。保存した時点で効くので 1 つだけ渡す。
    pub tab_order: crate::app_config::TabOrder,
}

/// 設定タブの状態を**まるごと**ページへ渡すスクリプト。差分にしない理由は
/// [`notifications_script`] と同じ。
pub fn settings_script(view: &SettingsView) -> String {
    let themes = view
        .themes
        .iter()
        .map(|t| {
            let swatch = match t.swatch {
                Some(colors) => format!(
                    "[{}]",
                    colors.iter().map(|c| json_string(c)).collect::<Vec<_>>().join(",")
                ),
                None => "null".to_string(),
            };
            format!(
                "{{name:{},group:{},swatch:{}}}",
                json_string(&t.name),
                json_string(t.group),
                swatch
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let size = |(w, h): (u32, u32)| format!("{{w:{w},h:{h}}}");
    let default_size = (
        crate::app_config::WINDOW_WIDTH as u32,
        crate::app_config::WINDOW_HEIGHT as u32,
    );
    let switch = |saved: bool, effective: bool| format!("{{saved:{saved},effective:{effective}}}");
    format!(
        "window.MdSettings && window.MdSettings.push({{theme:{},defaultTheme:{},autoDarkBg:{},themes:[{}],windowSize:{},defaultWindowSize:{},trusted:{},tabOrder:{}}});",
        json_string(view.theme),
        json_string(crate::theme::DEFAULT_NAME),
        json_string(&crate::theme::auto_dark_bg_hex()),
        themes,
        view.window_size.map(size).unwrap_or_else(|| "null".to_string()),
        size(default_size),
        switch(view.saved_policy.trusted, view.effective_policy.trusted),
        json_string(view.tab_order.as_str()),
    )
}

/// 開いているページのテーマの層を差し替えるスクリプト（#38）。CSS は丸ごと渡す——
/// ページは同梱テーマの CSS を持っていないし、ユーザーテーマはそもそも Rust 側にしか無い。
pub fn theme_script(theme_css: &str, appearance: crate::theme::Appearance) -> String {
    format!(
        "window.MdSettings && window.MdSettings.applyTheme({}, {});",
        json_string(theme_css),
        json_string(appearance.as_str())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ページが持つ `<script>` の中身を全部抜き出す。
    fn inline_scripts(page: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut rest = page;
        while let Some(i) = rest.find("<script") {
            rest = &rest[i..];
            let gt = rest.find('>').unwrap();
            let end = rest.find("</script>").unwrap();
            out.push(&rest[gt + 1..end]);
            rest = &rest[end + "</script>".len()..];
        }
        out
    }

    #[test]
    fn every_script_the_pages_emit_is_covered_by_a_hash() {
        let hashes = crate::csp::script_hashes();
        let policy = Policy::default();
        let shell = build_folder_html("t", "", "", &policy, crate::csp::APP_ORIGIN);
        let doc = build_html("<p>hi</p>", "t", "", "", "", &policy, crate::csp::APP_ORIGIN);
        for (name, page) in [("shell", &shell), ("doc", &doc)] {
            let scripts = inline_scripts(page);
            assert!(!scripts.is_empty(), "{name}");
            for src in scripts {
                assert!(
                    hashes.contains(&crate::csp::hash_of(src)),
                    "{name} のハッシュに無い script: {}",
                    &src[..src.len().min(80)]
                );
            }
        }
        // シェルは自前の script を全部持つ（列に余りが無い）。
        assert_eq!(inline_scripts(&shell).len(), hashes.len());
    }

    /// 先頭の空白と行コメント（`//`）を読み飛ばす。
    fn skip_leading_comments(mut s: &str) -> &str {
        loop {
            s = s.trim_start();
            match s.strip_prefix("//") {
                Some(rest) => s = rest.split_once('\n').map_or("", |(_, after)| after),
                None => return s,
            }
        }
    }

    #[test]
    fn every_app_script_returns_early_outside_the_top_frame() {
        let guarded = inline_script_sources().filter(|src| *src != HLJS_JS).chain([FOLDER_JS]);
        let mut count = 0;
        for src in guarded {
            let head: String = src.chars().take(60).collect();
            let body = skip_leading_comments(src)
                .strip_prefix("(function() {")
                .unwrap_or_else(|| panic!("即時関数で始まっていない: {head}"));
            assert!(
                skip_leading_comments(body).starts_with("if (window.top !== window) return;"),
                "トップのフレームでないときに抜けていない: {head}"
            );
            count += 1;
        }
        // 自前の script の列（PAGE_SCRIPTS とシェルの 3 本から hljs を除いたもの）と FOLDER_JS。
        assert_eq!(count, PAGE_SCRIPTS.len() + SHELL_SCRIPTS.len() - 1 + 1);
    }

    #[test]
    fn the_csp_meta_comes_right_after_the_charset_and_before_any_script() {
        let policy = Policy::default();
        for page in [
            build_folder_html("t", "", "", &policy, crate::csp::APP_ORIGIN),
            build_html("<p>hi</p>", "t", "", "", "", &policy, crate::csp::APP_ORIGIN),
        ] {
            let meta = page.find("<meta http-equiv=\"Content-Security-Policy\"").expect("meta が無い");
            let charset = page.find("<meta charset=\"utf-8\">\n").unwrap();
            assert_eq!(meta, charset + "<meta charset=\"utf-8\">\n".len());
            assert!(meta < page.find("<script").unwrap());
        }
    }

    #[test]
    fn the_shell_carries_no_per_launch_script() {
        // 起動のたびに変わる中身（INITIAL_FILES）が inline に残ると、ハッシュが合わずに止まる。
        let page = build_folder_html("t", "", "", &Policy::default(), crate::csp::APP_ORIGIN);
        assert!(!page.contains("INITIAL_FILES ="), "{}", &page[..200]);
    }

    /// 起動後にテーマを変えても、配信し直す初期ページが新しい層を持つこと。
    /// 古い層が残ると、WebContent が落ちて読み込み直したときに起動時のテーマへ戻る。
    #[test]
    fn swapping_the_theme_replaces_only_the_theme_layer() {
        let page = build_folder_html("t", "THEME_OLD", "CUSTOM", &Policy::default(), crate::csp::APP_ORIGIN);
        let swapped = swap_theme_style(&page, "THEME_OLD", "THEME_NEW");
        assert!(swapped.contains(r#"<style id="md-theme">THEME_NEW</style>"#), "{swapped}");
        assert!(!swapped.contains("THEME_OLD"));
        assert!(swapped.contains("<style>CUSTOM</style>"));
    }

    /// 保存していない初期サイズは `null` で渡す。ページはそれを見て「既定」と書く。
    #[test]
    fn settings_script_carries_the_whole_state() {
        let themes = vec![
            crate::theme::Choice {
                name: "nord".to_string(),
                group: "dark",
                swatch: Some(["#2e3440", "#d8dee9", "#88c0d0", "#a3be8c", "#bf616a"]),
            },
            crate::theme::Choice { name: "my\"theme".to_string(), group: "user", swatch: None },
        ];
        let off = crate::csp::Policy::default();
        let view = |window_size| SettingsView {
            theme: "nord",
            themes: &themes,
            window_size,
            saved_policy: off,
            effective_policy: off,
            tab_order: crate::app_config::TabOrder::Order,
        };
        let script = settings_script(&view(None));
        assert!(script.starts_with("window.MdSettings && window.MdSettings.push({"), "{script}");
        assert!(script.contains(r#"theme:"nord""#), "{script}");
        assert!(script.contains(r#"{name:"my\"theme",group:"user",swatch:null}"#), "{script}");
        assert!(
            script.contains(r##"{name:"nord",group:"dark",swatch:["#2e3440","#d8dee9","#88c0d0","#a3be8c","#bf616a"]}"##),
            "{script}"
        );
        assert!(script.contains("windowSize:null"), "{script}");
        assert!(script.contains(r##"defaultTheme:"default",autoDarkBg:"#0d1117""##), "{script}");
        assert!(script.contains("defaultWindowSize:{w:1280,h:700}"), "{script}");

        assert!(script.contains("trusted:{saved:false,effective:false}"), "{script}");

        let script = settings_script(&view(Some((1440, 900))));
        assert!(script.contains("windowSize:{w:1440,h:900}"), "{script}");
    }

    /// 保存した値といま効いている値は、別々に届くこと（⌘Q の後から効くので
    /// 食い違うことがある）。
    #[test]
    fn settings_script_carries_saved_and_effective_policies_apart() {
        use crate::csp::Policy;
        let script = settings_script(&SettingsView {
            theme: "default",
            themes: &[],
            window_size: None,
            saved_policy: Policy { trusted: true },
            effective_policy: Policy { trusted: false },
            tab_order: crate::app_config::TabOrder::Mru,
        });
        assert!(script.contains("trusted:{saved:true,effective:false}"), "{script}");
        assert!(script.contains(r#"tabOrder:"mru""#), "{script}");
    }

    /// テーマの CSS に `</style>` や `</script>` の綴りがあっても、渡す文字列から
    /// 抜け出さないこと（ユーザーテーマは何でも書ける）。
    #[test]
    fn theme_script_keeps_css_inside_the_string() {
        let script = theme_script("a{}</script><b>\n", crate::theme::Appearance::Dark);
        assert!(!script.contains("</script>"), "{script}");
        assert!(script.ends_with(r#", "dark");"#), "{script}");
    }

    /// 0 件でも呼び出しを作ること。作らないと、最後の 1 件が消えたときに
    /// ページが古い一覧を出したままになる。
    #[test]
    fn an_empty_list_still_produces_a_call() {
        assert_eq!(notifications_script(&[]), "window.MdNotify && window.MdNotify.push([]);");
    }

    /// 名乗りが無ければ何も流さない。流すと、名乗っていないタブまで名前の表を通る。
    #[test]
    fn no_origin_script_without_a_name() {
        assert_eq!(origins_script(&["/a.md".into()], &Default::default()), "");
    }

    #[test]
    fn the_origin_script_binds_every_id_to_the_same_name() {
        let o = crate::origin::Origin { title: Some("x</script>".into()), ..Default::default() };
        let s = origins_script(&["/a.md".into(), "/b.md".into()], &o);
        assert!(s.contains(r#"setOrigin(["/a.md","/b.md"], {"title":"x\u003c/script>""#), "{s}");
    }

    /// パスに `"` や `\` が入っていても、ページ側の JSON が壊れないこと。
    #[test]
    fn a_path_with_quotes_survives_the_trip_to_the_page() {
        let list = vec![crate::notifications::Entry {
            path: "/a/\"odd\"\\name.md".to_string(),
            at: 1_700_000_000,
            read: true,
            read_at: 1_700_000_100,
            origin: Default::default(),
        }];
        let script = notifications_script(&list);
        assert!(script.contains("at:1700000000"), "{script}");
        assert!(script.contains("read:true"), "{script}");
        assert!(!script.contains("\"odd\""), "生の引用符が漏れている: {script}");
    }

    /// 台帳の並び（届いた順）ではなく、未読が先の並びでページへ渡ること（#79）。
    #[test]
    fn the_page_gets_unread_rows_before_read_ones() {
        use crate::notifications::Entry;
        let e = |path: &str, read| Entry {
            path: path.into(),
            at: 1,
            read,
            read_at: 0,
            origin: Default::default(),
        };
        let script = notifications_script(&[e("/read.md", true), e("/unread.md", false)]);
        let (u, r) = (script.find("/unread.md").unwrap(), script.find("/read.md").unwrap());
        assert!(u < r, "{script}");
    }

    #[test]
    fn drawio_block_becomes_mxgraph_div() {
        let md = "```drawio\n<mxGraphModel><root>A &amp; \"B\"</root></mxGraphModel>\n```\n";
        let body = render_body(md);
        assert!(body.contains("class=\"mxgraph\""), "missing mxgraph class: {body}");
        assert!(body.contains("data-mxgraph=\""), "missing data attr: {body}");
        // `<` は json_string が `<` に、`>` は attr_escape が `&gt;` にする。どちらも
        // ブラウザの JSON パースで `<`/`>` に戻るので drawio には正しく渡り、かつ属性を
        // 生の山括弧で抜け出さない（`</script>` や属性破りを防ぐ）。
        assert!(body.contains("\\u003cmxGraphModel&gt;"), "xml not escaped: {body}");
        assert!(!body.contains("<mxGraphModel>"), "raw angle brackets leaked: {body}");
        assert!(body.contains("&quot;xml&quot;"), "json quotes not escaped: {body}");
        // 属性から抜け出すような、エスケープされていない生の二重引用符が無いこと
        assert!(!body.contains("data-mxgraph=\"{\"highlight"), "attr not escaped: {body}");
    }

    #[test]
    fn mermaid_block_still_works() {
        let body = render_body("```mermaid\ngraph LR\nA-->B\n```\n");
        assert!(body.contains("class=\"mermaid\""), "{body}");
    }

    #[test]
    fn build_html_no_longer_inlines_diagram_libs() {
        // mermaid だけで約 3MB。遅延ロードにより、ページは小さく保たれるはず。
        let page = build_html("<p>hi</p>", "t", "", "", "", &Policy::default(), crate::csp::APP_ORIGIN);
        assert!(page.len() < 1_000_000, "page too large, libs likely inlined: {} bytes", page.len());
        assert!(page.contains("<p>hi</p>"));
    }

    // ── コメント機能: data-src-line 注入 ─────────────────────────
    #[test]
    fn frontmatter_shifts_src_line_to_file_lines() {
        // フロントマターがあっても data-src-line は「ファイルの行」を指す。ここがずれると
        // raw 表示（1 行 1 ユニット）とプレビューで同じコメントが別の行を指してしまう。
        let md = "---\ntitle: t\n---\n\n# 見出し\n\n段落。\n";
        let (_, body) = parse_frontmatter(md);
        assert_eq!(body_line_offset(md, body), 3);
        let html = render_body_in(body, None, body_line_offset(md, body));
        assert!(html.contains("<h1 data-src-line=\"5\">"), "heading: {html}");
        assert!(html.contains("<p data-src-line=\"7\">"), "paragraph: {html}");
    }

    #[test]
    fn frontmatter_block_is_one_unit() {
        // フロントマターのブロック自体もコメント単位（1 行目〜終わりの `---`）。
        // raw でフロントマターの行に付けたコメントの錨がここになる。
        let md = "---\ntitle: t\nauthor: z\n---\n\n# 見出し\n";
        let (pairs, body) = parse_frontmatter(md);
        let html = render_frontmatter_html(&pairs, body_line_offset(md, body));
        assert!(
            html.contains(r#"<div class="frontmatter" data-src-line="1" data-src-end-line="4">"#),
            "frontmatter unit: {html}"
        );
    }

    #[test]
    fn frontmatter_src_line_handles_crlf() {
        // CRLF でも飛ばした行数の数え方（\n の個数）は変わらない。
        let md = "---\r\ntitle: t\r\n---\r\n\r\n# 見出し\r\n";
        let (_, body) = parse_frontmatter(md);
        assert_eq!(body_line_offset(md, body), 3);
        let html = render_body_in(body, None, body_line_offset(md, body));
        assert!(html.contains("<h1 data-src-line=\"5\">"), "crlf heading: {html}");
    }


    #[test]
    fn src_line_on_common_units() {
        // 1:見出し 3:段落 5,6:リスト 8〜:コードブロック
        let md = "# H\n\npara\n\n- a\n- b\n\n```\ncode\n```\n";
        let body = render_body(md);
        assert!(body.contains("<h1 data-src-line=\"1\">"), "heading: {body}");
        assert!(body.contains("<p data-src-line=\"3\">"), "paragraph: {body}");
        assert!(body.contains("<li data-src-line=\"5\">"), "li a: {body}");
        assert!(body.contains("<li data-src-line=\"6\">"), "li b: {body}");
        assert!(body.contains("class=\"code-wrapper\" data-src-line=\"8\""), "code: {body}");
    }

    #[test]
    fn src_end_line_multiline_paragraph() {
        // 複数行にまたがる段落は data-src-end-line を持つ。
        let md = "line one\nline two\nline three\n";
        let body = render_body(md);
        assert!(
            body.contains("<p data-src-line=\"1\" data-src-end-line=\"3\">"),
            "multiline paragraph end-line: {body}"
        );
    }

    #[test]
    fn src_line_li_not_off_by_one() {
        // loose list（項目間に空行）でも li の end-line が末尾空行を含まないこと。
        let md = "- a\n\n- b\n";
        let body = render_body(md);
        // 項目 a は 1 行だけ。:1-2 のように空行を巻き込んではならない。
        assert!(body.contains("<li data-src-line=\"1\">"), "li a should be single-line: {body}");
        assert!(!body.contains("data-src-end-line=\"2\""), "li a must not include blank line: {body}");
    }

    // ── コメント機能: テーブルの非回帰（push_html 状態機械を壊さない） ──

    #[test]
    fn table_alignment_preserved_in_body() {
        // アライメント付きテーブルは body セルにも text-align が残る。
        let md = "| A | B |\n|:--|--:|\n| 1 | 2 |\n";
        let body = render_body(md);
        assert!(body.contains("<td style=\"text-align: left\">"), "body left align lost: {body}");
        assert!(body.contains("<td style=\"text-align: right\">"), "body right align lost: {body}");
        // テーブル全体がブロック単位のコメント対象になる。
        assert!(body.contains("class=\"table-wrap\" data-src-line=\"1\""), "table-wrap src-line: {body}");
    }

    #[test]
    fn second_table_header_is_th() {
        // 2 つ目のテーブルでもヘッダが <th> のまま（<td> に化けない）。
        let md = "| A | B |\n|---|---|\n| 1 | 2 |\n\npara\n\n| C | D |\n|---|---|\n| 3 | 4 |\n";
        let body = render_body(md);
        // ヘッダセルの <td> 化が起きていないこと。
        assert!(!body.contains("<thead><tr><td"), "2nd table header became <td>: {body}");
        assert_eq!(body.matches("<th>").count(), 4, "expected 4 header cells: {body}");
    }

    #[test]
    fn details_summary_get_src_line() {
        let md = "<details>\n<summary>x</summary>\n\nbody\n\n</details>\n";
        let body = render_body(md);
        assert!(body.contains("<details data-src-line=\"1\">"), "details: {body}");
        assert!(body.contains("<summary data-src-line=\"2\">"), "summary: {body}");
        // 閉じタグを誤爆していないこと。
        assert!(body.contains("</details>"), "closing details missing: {body}");
        assert!(!body.contains("</details data-src-line"), "closing tag wrongly injected: {body}");
        // 別々の行なので「何番目か」は付かない。
        assert!(!body.contains("data-src-nth"), "nth on separate lines: {body}");
    }

    #[test]
    fn details_summary_on_one_line_are_told_apart() {
        let md = "<details><summary>x</summary>\n\nbody\n\n</details>\n\n<details><summary>y</summary>\n\n</details>\n";
        let body = render_body(md);
        assert!(
            body.contains(r#"<details data-src-line="1"><summary data-src-line="1" data-src-nth="2">"#),
            "first pair: {body}"
        );
        // 次の行では数え直す。
        assert!(
            body.contains(r#"<details data-src-line="7"><summary data-src-line="7" data-src-nth="2">"#),
            "second pair: {body}"
        );
    }

    #[test]
    fn crlf_line_numbers() {
        let md = "# H\r\n\r\npara\r\n";
        let body = render_body(md);
        assert!(body.contains("<h1 data-src-line=\"1\">"), "crlf heading: {body}");
        assert!(body.contains("<p data-src-line=\"3\">"), "crlf paragraph: {body}");
    }

    #[test]
    fn empty_and_multibyte_no_panic() {
        // 空・マルチバイトでパニックしないこと（境界安全性）。
        let _ = render_body("");
        let _ = render_body("# 日本語の見出し\n\nマルチバイト段落なのだ。\n");
    }

    // ── 単独行ファイルリンクのコード埋め込み ──

    /// 一時ディレクトリに 3 行のファイルを置き、その中で markdown を描画する。
    fn render_in_tempdir(md: &str, name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("md-html-embed-{}", name));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.txt"), "one\ntwo\nthree\n").unwrap();
        render_body_in(md, Some(&DocBase::new(&dir, &dir)), 0)
    }

    #[test]
    fn standalone_file_link_becomes_code_embed() {
        let body = render_in_tempdir("[f](./f.txt#L2)\n", "standalone");
        assert!(body.contains("class=\"code-wrapper has-filename code-embed\""), "{body}");
        // 段落ではなくコード埋め込みになり、リンクは残らない。
        assert!(!body.contains("<a href"), "link should be replaced: {body}");
        assert!(body.contains(">two</code>"), "wrong line embedded: {body}");
        // コードブロックや表と同じくブロック単位でコメントできる。
        assert!(body.contains("code-embed\" data-src-line=\"1\""), "src-line missing: {body}");
    }

    #[test]
    fn inline_file_link_stays_a_link() {
        let body = render_in_tempdir("見て [f](./f.txt#L2) なのだ。\n", "inline");
        // 展開はされないが、href はドキュメント基準の URL に畳まれる。
        assert!(body.contains("<a href=\"/f.txt#L2\">"), "{body}");
        assert!(!body.contains("code-embed"), "should not embed inline link: {body}");
    }

    // ── 外部の画像などの置き換え（extmedia） ──

    fn render_with_policy(md: &str, policy: Policy) -> String {
        let dir = std::path::PathBuf::from("/proj/docs");
        let root = std::path::PathBuf::from("/proj");
        render_body_in(md, Some(&DocBase::new(&dir, &root).with_policy(policy)), 0)
    }

    #[test]
    fn external_markdown_image_becomes_an_open_link_when_external_is_off() {
        let body = render_with_policy("![構成図](https://example.com/arch.png)\n", Policy::default());
        assert!(body.contains(r#"<a class="md-ext-media" href="https://example.com/arch.png""#), "{body}");
        assert!(body.contains("外部の画像: 構成図（example.com）"), "{body}");
        assert!(!body.contains("<img"), "{body}");
        // 手元の画像はそのまま（相対パスは文書の場所で畳んだうえで）。
        let body = render_with_policy("![a](fig.png)\n", Policy::default());
        assert!(body.contains(r#"<img src="/docs/fig.png" alt="a" />"#), "{body}");
    }

    #[test]
    fn readme_badge_becomes_a_chip_inside_its_link() {
        let md = "[![CI](https://github.com/o/r/actions/workflows/ci.yml/badge.svg)](https://github.com/o/r/actions)\n";
        let body = render_with_policy(md, Policy::default());
        assert!(body.contains(r#"<a href="https://github.com/o/r/actions"><span class="md-ext-chip" title="github.com">CI</span></a>"#), "{body}");
        assert_eq!(body.matches("<a ").count(), 1, "{body}");
    }

    #[test]
    fn multi_line_raw_picture_becomes_one_link() {
        let md = "<picture>\n  <source media=\"(prefers-color-scheme: dark)\" srcset=\"https://e.example/d.png\">\n  <img src=\"https://e.example/l.png\" alt=\"ロゴ\">\n</picture>\n";
        let body = render_with_policy(md, Policy::default());
        assert_eq!(body.matches("md-ext-media").count(), 1, "{body}");
        assert!(!body.contains("<source") && !body.contains("<img"), "{body}");
    }

    #[test]
    fn external_media_is_kept_when_trusted() {
        let on = Policy { trusted: true };
        let body = render_with_policy("![a](https://example.com/a.png)\n\n<iframe src=\"https://e.example/x\"></iframe>\n", on);
        assert!(body.contains(r#"<img src="https://example.com/a.png""#), "{body}");
        assert!(body.contains(r#"<iframe src="https://e.example/x">"#), "{body}");
        assert!(!body.contains("md-ext-"), "{body}");
    }

    #[test]
    fn raw_srcset_candidates_resolve_against_the_document() {
        let body = render_with_policy("<img srcset=\"fig.png 1x, ../big.png 2x\" src=\"fig.png\">\n", Policy::default());
        assert!(body.contains(r#"srcset="/docs/fig.png 1x, /big.png 2x""#), "{body}");
    }

    #[test]
    fn embedding_is_off_without_base_dir() {
        // 基準が無ければ（単体テストの render_body 経路）展開も URL 書き換えもしない。
        let body = render_body("[f](./f.txt#L2)\n");
        assert!(body.contains("<a href=\"./f.txt#L2\">"), "{body}");
        assert!(!body.contains("code-embed"), "{body}");
    }

    #[test]
    fn paragraph_with_two_links_is_not_embedded() {
        let body = render_in_tempdir("[a](./f.txt#L1)[b](./f.txt#L2)\n", "twolinks");
        assert!(!body.contains("code-embed"), "{body}");
        assert_eq!(body.matches("<a href").count(), 2, "{body}");
    }

    // ── 裸 URL の自動リンク化 ──

    fn hrefs(body: &str) -> Vec<String> {
        body.match_indices("<a href=\"")
            .map(|(i, m)| {
                let rest = &body[i + m.len()..];
                rest[..rest.find('"').unwrap()].to_string()
            })
            .collect()
    }

    #[test]
    fn bare_url_becomes_a_link() {
        let body = render_body("見て https://example.com/a なのだ。\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/a"], "{body}");
    }

    #[test]
    fn bare_url_in_various_containers() {
        let cases = [
            "- https://example.com/a\n",
            "| a |\n| --- |\n| https://example.com/a |\n",
            "**https://example.com/a**\n",
            "> [!NOTE]\n> https://example.com/a\n",
            "# https://example.com/a\n",
        ];
        for md in cases {
            let body = render_body(md);
            assert_eq!(hrefs(&body), vec!["https://example.com/a"], "md={md:?} body={body}");
        }
    }

    #[test]
    fn url_in_inline_code_stays_text() {
        let body = render_body("`https://example.com/a` なのだ。\n");
        assert!(hrefs(&body).is_empty(), "{body}");
        assert!(body.contains("<code>https://example.com/a</code>"), "{body}");
    }

    #[test]
    fn url_in_code_block_stays_text() {
        let body = render_body("```\nsee https://example.com/a\n```\n");
        assert!(hrefs(&body).is_empty(), "{body}");
        // インデントされたコードブロックも同じ。
        let body = render_body("    see https://example.com/a\n");
        assert!(hrefs(&body).is_empty(), "{body}");
    }

    #[test]
    fn angle_autolink_is_not_double_linked() {
        let body = render_body("<https://example.com/a>\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/a"], "{body}");
        assert_eq!(body.matches("<a ").count(), 1, "{body}");
    }

    #[test]
    fn inline_link_with_url_text_is_not_nested() {
        let body = render_body("[https://example.com/a](https://example.com/b)\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/b"], "{body}");
        assert_eq!(body.matches("<a ").count(), 1, "{body}");
    }

    #[test]
    fn trailing_punctuation_is_excluded() {
        for suffix in ["。", ".", ",", "!", "?", ":", ";", "、", "」", "&gt;", "*", "'"] {
            let md = format!("x https://example.com/a{suffix} y\n");
            let body = render_body(&md);
            assert_eq!(hrefs(&body), vec!["https://example.com/a"], "suffix={suffix:?} {body}");
        }
    }

    #[test]
    fn parens_are_balanced() {
        let body = render_body("(https://example.com/a) なのだ。\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/a"], "{body}");
        let body = render_body("https://ja.wikipedia.org/wiki/Foo_(bar) なのだ。\n");
        assert_eq!(hrefs(&body), vec!["https://ja.wikipedia.org/wiki/Foo_(bar)"], "{body}");
    }

    #[test]
    fn full_width_neighbors_are_handled() {
        // 直前が全角でも開始を許し、全角が来たら URL を打ち切る。
        let body = render_body("詳細はhttps://example.com/aを参照。\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/a"], "{body}");
        assert!(body.contains("を参照。"), "trailing text lost: {body}");
        // 全角括弧も打ち切りの規則ひとつで外れる。
        let body = render_body("（https://example.com/a）\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/a"], "{body}");
    }

    #[test]
    fn image_alt_with_url_is_not_broken() {
        let body = render_body("![https://example.com/a](./x.png)\n");
        assert!(hrefs(&body).is_empty(), "{body}");
        assert!(body.contains("alt=\"https://example.com/a\""), "{body}");
    }

    #[test]
    fn multiple_urls_in_one_paragraph() {
        let body = render_body("a https://example.com/1 b http://example.com/2 c\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/1", "http://example.com/2"], "{body}");
    }

    #[test]
    fn url_query_ampersand_is_escaped() {
        let body = render_body("https://example.com/a?x=1&y=2\n");
        assert_eq!(hrefs(&body), vec!["https://example.com/a?x=1&amp;y=2"], "{body}");
    }

    #[test]
    fn bare_url_paragraph_is_not_code_embedded() {
        // 単独リンクだけの段落に見えるが、スキーム付きなのでコード埋め込みは走らない。
        let body = render_in_tempdir("https://example.com/f.txt\n", "bareurl");
        assert!(!body.contains("code-embed"), "{body}");
        assert_eq!(hrefs(&body), vec!["https://example.com/f.txt"], "{body}");
    }

    #[test]
    fn open_files_script_escapes_quotes_and_backslashes() {
        let s = open_files_script(&[r#"/tmp/a"b\c.md"#.to_string()]);
        assert_eq!(s, r#"window.MdOpenFiles && window.MdOpenFiles(["/tmp/a\"b\\c.md"]);"#);
    }

    #[test]
    fn open_files_script_keeps_the_given_order() {
        let s = open_files_script(&["/a.md".to_string(), "/b.md".to_string()]);
        assert!(s.contains(r#"["/a.md","/b.md"]"#), "{s}");
    }

    #[test]
    fn root_failed_script_escapes_the_identifier() {
        let s = root_failed_script(r#"/tmp/a"b\c"#);
        assert_eq!(s, "window.MdRootFailed && window.MdRootFailed(\"/tmp/a\\\"b\\\\c\");");
    }

    #[test]
    fn toast_script_passes_the_message_as_a_js_string() {
        let s = toast_script("a\"</script>");
        assert!(s.starts_with("window.MdCommon && MdCommon.toast && MdCommon.toast(\""), "{s}");
        assert!(!s.contains("</script>"), "{s}");
    }

    #[test]
    fn open_files_script_is_empty_for_no_files() {
        assert_eq!(open_files_script(&[]), "");
    }
}
