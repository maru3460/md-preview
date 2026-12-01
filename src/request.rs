use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use crate::csp::{Kind, Policy};
use crate::html::{attr_escape, build_html, html_escape, json_string, parse_frontmatter, render_body_in, render_frontmatter_html, BUILTIN_LIBS};
use crate::fsread::{is_automount_path, open_regular, read_regular, read_regular_string, too_large_message, ReadError, ASSET_MAX_BYTES, TEXT_MAX_BYTES};
use crate::urlpath::{asset_url, display_id, DocBase, ABS_PREFIX};
pub use crate::urlpath::{file_id, percent_decode};


type Response = wry::http::Response<Cow<'static, [u8]>>;

/// リクエストのヘッダ。いま見るのは `Range` だけ（動画・音声の部分配信）。
pub use wry::http::{HeaderMap, HeaderName, HeaderValue};

/// すべての応答に付ける。WebKit にディスクキャッシュを作らせないため。
///
/// 付けないと、ヘッダを見て貯めるかどうかをブラウザが自分で決める（実測で
/// `~/Library/Caches/md` が 15MB まで育っていた）。ここで貯める価値は無い:
/// vendor の JS はバイナリ埋め込みでメモリから配っており、キャッシュから読むより速い。
/// むしろ古い内容が返ってホットリロードが効かなくなる方が困る。
const NO_STORE: (&str, &str) = ("Cache-Control", "no-store");

pub fn ok_response(content_type: &str, body: Vec<u8>) -> Response {
    wry::http::Response::builder()
        .header("Content-Type", content_type)
        .header(NO_STORE.0, NO_STORE.1)
        .body(Cow::Owned(body))
        .unwrap()
}

pub fn not_found_response() -> Response {
    wry::http::Response::builder()
        .status(404)
        .header(NO_STORE.0, NO_STORE.1)
        .body(Cow::Borrowed(b"Not Found" as &[u8]))
        .unwrap()
}

pub fn guess_mime(path: &Path) -> &'static str {
    // 判定側（is_html / is_md / JS の isHtmlPath）は拡張子を case-insensitive に見るので、
    // 配信側も小文字化して揃える。揃えないと `.HTML` が octet-stream で返り iframe が空白になる。
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("bmp") => "image/bmp",
        // html を iframe で描画するので、本体と、そこから参照される css/js/フォント/
        // 画像などのサブリソースも正しい Content-Type で返す（WKWebView は strict-MIME
        // で text/css・text/javascript 以外の CSS/JS 適用を拒否するため）。
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        // 手元の PDF（`<embed>` / `<object>`）と動画・音声。ヘッダの CSP と一緒に
        // `nosniff` を付けるので、octet-stream のままにせず型を名乗る。
        Some("pdf") => "application/pdf",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("ogv") => "video/ogg",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga") => "audio/ogg",
        _ => "application/octet-stream",
    }
}

pub fn extension_to_hljs_lang(path: &Path) -> &'static str {
    // guess_mime と揃えて拡張子は case-insensitive に見る（`.RS` でも rust 扱い）。
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("md" | "markdown") => "markdown",
        Some("rs") => "rust",
        Some("js" | "mjs" | "cjs") => "javascript",
        Some("ts") => "typescript",
        Some("tsx" | "jsx") => "javascript",
        Some("py") => "python",
        Some("go") => "go",
        Some("java") => "java",
        Some("c" | "h") => "c",
        Some("cpp" | "cc" | "cxx" | "hpp") => "cpp",
        Some("cs") => "csharp",
        Some("rb") => "ruby",
        Some("sh" | "bash" | "zsh" | "fish") => "bash",
        Some("json") => "json",
        Some("yaml" | "yml") => "yaml",
        Some("toml") => "toml",
        Some("html" | "htm" | "xml") => "xml",
        Some("css") => "css",
        Some("scss" | "sass") => "scss",
        Some("sql") => "sql",
        Some("kt" | "kts") => "kotlin",
        Some("swift") => "swift",
        Some("lua") => "lua",
        Some("php") => "php",
        _ => "plaintext",
    }
}

/// ツリーの 1 つのフォルダに出す項目の上限。超えたぶんは読まずに打ち切り、末尾に
/// `"kind":"more"` の項目（`limit` に上限）を足して知らせる（folder.js が注記の行にする）。
///
/// 読みながら打ち切るので、数千万の項目を持つフォルダでもメモリと並べ替えはこの件数で済む。
/// 引き換えに、打ち切ったフォルダでは「名前順で最初の N 件」ではなく「読んだ順の N 件を
/// 名前順に並べたもの」になる（全部を読まないと名前順の先頭は決まらない）。
const DIR_LIST_MAX: usize = 10_000;

pub fn list_dir_json(dir: &Path) -> Vec<u8> {
    list_dir_json_capped(dir, DIR_LIST_MAX)
}

fn list_dir_json_capped(dir: &Path, max: usize) -> Vec<u8> {
    let mut dirs: Vec<(String, String)> = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();
    let mut truncated = false;

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if dirs.len() + files.len() >= max {
                truncated = true;
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let entry_path = entry.path();
            let id = file_id(&entry_path);

            if entry_path.is_dir() {
                dirs.push((name, id));
            } else {
                files.push((name, id));
            }
        }
    }

    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut items: Vec<String> = Vec::new();
    for (name, path) in dirs {
        items.push(format!(r#"{{"name":{},"path":{},"kind":"dir"}}"#, json_string(&name), json_string(&path)));
    }
    for (name, path) in files {
        items.push(format!(r#"{{"name":{},"path":{},"kind":"file"}}"#, json_string(&name), json_string(&path)));
    }
    if truncated {
        items.push(format!(r#"{{"kind":"more","limit":{}}}"#, max));
    }

    format!("[{}]", items.join(",")).into_bytes()
}

/// ファイル検索（⌘P）へ渡す一覧の上限。巨大リポジトリで walk が返ってこなくなるのを
/// 防ぐため、件数と深さの両方で切る。打ち切ったら `truncated:true` を添えて返し、
/// クライアント側が「一部のみ」と明示できるようにする。
const FILE_LIST_MAX: usize = 20_000;
const FILE_LIST_MAX_DEPTH: usize = 16;
const FILE_LIST_MAX_DIRS: usize = 50_000;

/// ツリーのドット判定（`md_presence`）の上限。ファイル一覧と別の値なのは、走り方が
/// 違うから。一覧は ⌘P を開いた時に 1 本だけ走り、1 回で全部を出し切る必要がある。
/// ドットは折りたたみを開くたびにフォルダ行の数だけ走り、聞かれたディレクトリが毎回
/// 起点になる（1 段開けば予算が補充される）。だから浅く・少なく切ってよい。
/// 件数に相当する上限が無いのは、返すのが 3 値で「出力の大きさ」という概念が無いため。
/// 実コストは `read_dir` の回数にほぼ比例するので、それを直接縛れば足りる。
const HAS_MD_MAX_DEPTH: usize = 8;
const HAS_MD_MAX_DIRS: usize = 2_000;

/// 再帰探索から外すディレクトリ名。「読む対象ではないのに数万ファイルある」ものだけを
/// 挙げる（VCS の内部・依存物・ビルド生成物）。ここで外してもサイドバーのツリーは
/// 従来どおり全部見せるので、到達できなくなるファイルは無い。
///
/// 利用者は `collect_files`（⌘P の一覧）と `md_presence`（ツリーのドット）の 2 つ。
/// ドット側に通したことで、その意味は「配下のどこかに md」ではなく「除外リストの外の
/// どこかに md」になった。結果として `proj/node_modules/pkg/readme.md` だけを持つ
/// `proj` は暗いまま、その中の `node_modules` 行にはドットが点く、という見え方になる。
/// 親より子が明るいのは妙だが、ドットは「読む価値のある md の在り処」の印なので、
/// 依存物の同梱 README で親を光らせるほうが誤りだと判断した。
/// 逆に `.github` `.vscode` のような設定系は読みたい対象なので、隠しディレクトリを
/// 一律で外すことはしない。
fn is_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | ".turbo"
            | ".parcel-cache"
            | ".cache"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".mypy_cache"
            | ".pytest_cache"
            | ".ruff_cache"
            | ".gradle"
            | ".idea"
            | ".terraform"
            | "Pods"
    )
}

/// 探索を打ち切った理由。どの上限に当たったかで警告の文面が変わるので、
/// `bool` に畳まず理由まで持ち帰る（「20,000 件で打ち切り」と出したのに実際は
/// 深さで切れていた、という嘘を防ぐため）。
#[derive(Debug, PartialEq, Eq)]
enum Truncation {
    /// ファイル件数の上限に当たって探索自体を止めた。
    Files,
    /// 読んだディレクトリ数の上限に当たって探索自体を止めた。
    Dirs,
    /// 深すぎる枝を刈った。探索自体は最後まで回っている。
    Depth,
}

/// root 以下のファイルを識別子（絶対パス）で `out` に集める。打ち切ったら理由を返す。
///
/// **幅優先で辿る**。深さ優先だと、上限に当たったときに「名前順で最初の枝だけ全部」という
/// 偏り方をする。例えば `md /` では `/Applications` の `.app` の中身で 20,000 件を使い切り、
/// `/Users` に一度も到達しない。幅優先なら上限は「深い階層」を削るだけなので、どこを
/// ルートにしても浅い階層は必ず一覧に入る（クエリ未入力の一覧も浅い順になる）。
///
/// 各階層は「ファイル（名前順）→ サブディレクトリ（名前順）」の順に処理する。
/// シンボリックリンクのディレクトリは辿らない（`file_type()` はリンクを追わないので
/// `is_dir()` が false になる）。循環でハングするのを構造的に防ぐため。
///
/// 1 つのディレクトリの中も、上限まで読んだところで打ち切る（数千万の項目を持つディレクトリを
/// 全部読んで並べてから切ると、メモリと並べ替えの時間がそのぶん伸びる）。打ち切った階層は
/// 「読んだ順の一部を名前順に並べたもの」になる。
fn collect_files(root: &Path, out: &mut Vec<String>) -> Option<Truncation> {
    collect_files_capped(root, out, FILE_LIST_MAX, FILE_LIST_MAX_DIRS)
}

/// [`collect_files`] の中身。上限を引数で受けるのは、テストで数万のファイルを作らずに
/// 打ち切りを確かめるため。
fn collect_files_capped(root: &Path, out: &mut Vec<String>, max_files: usize, max_dirs: usize) -> Option<Truncation> {
    // (ディレクトリ, 深さ)。pop_front / push_back で階層順に処理する。
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = std::collections::VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));
    let mut visited_dirs = 0usize;
    // 深さ上限で刈った枝があったか。刈っても探索は続くので、最後まで回ってから報告する。
    let mut deep_skipped = false;
    // 積めなかったサブディレクトリがあったか。積めなかった枝は読まないが、探索は続ける
    // （深さの刈り込みと同じく、最後まで回ってから報告する）。
    let mut dirs_dropped = false;

    while let Some((dir, depth)) = queue.pop_front() {
        if out.len() >= max_files {
            return Some(Truncation::Files);
        }
        // ファイルが少なくディレクトリだけが膨大な木で、キューと read_dir が
        // 際限なく増えるのを防ぐ（ファイル件数の上限だけでは止まらないため）。
        visited_dirs += 1;
        if visited_dirs > max_dirs {
            return Some(Truncation::Dirs);
        }

        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut files: Vec<String> = Vec::new();
        let mut subdirs: Vec<PathBuf> = Vec::new();
        // この階層で受け取れる数。ファイルは一覧の残り、サブディレクトリは「この先 read_dir
        // できる残り」（キューに積んであるぶんを引く）。超えたぶんは持たない。
        let files_left = max_files - out.len();
        let dirs_left = max_dirs.saturating_sub(visited_dirs + queue.len());
        // 持たずに読み飛ばすだけでも、項目が数千万あれば時間は掛かる。1 つの階層で読む数にも
        // 上限を掛ける。除外や深さで捨てた項目も数えるので、まだ持てるファイルが残っていても
        // 打ち切ることがある（そのときは「ディレクトリの上限」として報告する）。
        let read_max = files_left + dirs_left;
        let mut files_cut = false;
        for (read, entry) in entries.flatten().enumerate() {
            if files.len() >= files_left {
                files_cut = true;
                break;
            }
            if read >= read_max {
                dirs_dropped = true;
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                // 除外リストは意図した除外なので報告しない。深さ上限は「見えていない
                // ファイルがある」ことを伝えたいので区別して記録する。
                if is_skipped_dir(&name) {
                    continue;
                }
                if depth + 1 > FILE_LIST_MAX_DEPTH {
                    deep_skipped = true;
                    continue;
                }
                if subdirs.len() >= dirs_left {
                    dirs_dropped = true;
                    continue;
                }
                subdirs.push(entry.path());
            } else {
                files.push(name);
            }
        }
        files.sort();
        subdirs.sort();

        for name in files {
            out.push(file_id(&dir.join(name)));
        }
        if files_cut {
            return Some(Truncation::Files);
        }
        for sub in subdirs {
            queue.push_back((sub, depth + 1));
        }
    }
    if dirs_dropped {
        Some(Truncation::Dirs)
    } else if deep_skipped {
        Some(Truncation::Depth)
    } else {
        None
    }
}

/// 配下に Markdown があるか。予算を使い切って答えが出なければ `Unknown`。
///
/// `Truncation` を使い回さないのは、`Truncation::Files` がこちらでは絶対に起きない
/// ＝到達しない variant を型に抱えることになるため。`Option<bool>` も採らない
/// （`None` が「不明」なのか「読めなかった」なのか、呼ぶ側から区別できない）。
#[derive(Debug, PartialEq, Eq)]
enum MdPresence {
    Yes,
    No,
    /// 予算を使い切って答えが出なかった。「無い」と言い切らないための 3 つ目。
    Unknown,
}

/// `dir` の配下に Markdown があるかを、予算の範囲で調べる。
///
/// **幅優先で辿る**。理由は `collect_files` と共通（深さ優先は上限に当たったときに
/// 「名前順で最初の枝だけ深く」という偏り方をする）だが、こちらにはもう 1 つある。
/// 大多数のフォルダは直下に README.md を持つので、幅優先なら `read_dir` 1 回で
/// `Yes` が返る。深さ優先だと名前順で最初のサブディレクトリへ先に潜ってしまう。
///
/// 時間による打ち切りは置かない。マシンの負荷で同じフォルダの答えが変わると、
/// ドットが点いたり消えたりする。件数で切れば同じ木には必ず同じ答えが出る。
///
/// 走査の中断（`AtomicBool` 等）も持たない。畳んだフォルダの走査を止めたくなるが、
/// 予算が入った今は 1 本の最悪コストが `read_dir` を `HAS_MD_MAX_DIRS` 回で有界。
/// 止めるには wry のカスタムプロトコルとは別の通知経路と、パスごとのフラグ登録簿が
/// 要る（`RequestContext` に共有可変状態が生える）。割に合わないので、
/// 「要らなくなったものを投げない」側は `folder.js` の待ち行列が持つ。
fn md_presence(dir: &Path) -> MdPresence {
    // (ディレクトリ, 深さ)。pop_front / push_back で階層順に処理する。
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = std::collections::VecDeque::new();
    queue.push_back((dir.to_path_buf(), 0));
    let mut visited_dirs = 0usize;
    // 深さ上限で刈った枝があったか。刈っても他の枝は歩くので、最後まで回してから使う。
    let mut deep_skipped = false;

    while let Some((current, depth)) = queue.pop_front() {
        visited_dirs += 1;
        if visited_dirs > HAS_MD_MAX_DIRS {
            return MdPresence::Unknown;
        }
        // 読めないディレクトリは展開しても空なので、提示できる md は無い＝ No 側へ倒す。
        // Unknown にはしない。Unknown は「予算切れ」だけを指す語に保ちたいため
        // （引き換えに、権限で読めない枝は畳んで開き直しても再挑戦しない）。
        let Ok(entries) = std::fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                // 除外リストは意図した除外なので Unknown にしない。Unknown は
                // 「予算切れ」だけを指す語に保つ。起点そのものは除外しないので、
                // `?has_md=node_modules` と聞かれれば中身を見る。
                if is_skipped_dir(&name.to_string_lossy()) {
                    continue;
                }
                if depth + 1 > HAS_MD_MAX_DEPTH {
                    deep_skipped = true;
                    continue;
                }
                queue.push_back((entry.path(), depth + 1));
            } else if classify_ext(Path::new(&name)) == ViewKind::Markdown {
                return MdPresence::Yes;
            }
        }
    }

    // 刈った枝があっても、他の枝で見つかっていれば上で Yes を返している。
    // ここに来るのは「見つからなかった」場合だけなので、刈った＝答えが出ていない。
    if deep_skipped {
        MdPresence::Unknown
    } else {
        MdPresence::No
    }
}

/// ファイル検索（⌘P）用に、root 以下の全ファイルを識別子（絶対パス）の JSON で返す。
/// 画面に出す形へ畳むのは JS 側（`MdCommon.idToDisplay`）。
///
/// 打ち切った時は `reason` と、その理由に対応する上限値 `limit` を添える。上限の数値を
/// JS 側に二重定義せず、警告文を必ず実際の上限と一致させるため（片方だけ直して文面が
/// 嘘になるのを防ぐ）。
fn handle_files(root_dir: &Path) -> Response {
    let mut paths: Vec<String> = Vec::new();
    let trunc = collect_files(root_dir, &mut paths);
    let (reason, limit) = match trunc {
        None => ("", 0),
        Some(Truncation::Files) => ("files", FILE_LIST_MAX),
        Some(Truncation::Dirs) => ("dirs", FILE_LIST_MAX_DIRS),
        Some(Truncation::Depth) => ("depth", FILE_LIST_MAX_DEPTH),
    };
    let items: Vec<String> = paths.iter().map(|p| json_string(p)).collect();
    let body = format!(
        r#"{{"files":[{}],"truncated":{},"reason":"{}","limit":{}}}"#,
        items.join(","),
        trunc.is_some(),
        reason,
        limit
    );
    ok_response("application/json; charset=utf-8", body.into_bytes())
}

/// 変更のあるファイルの一覧（⌘P が変更のあるファイルを先に出すために使う）。
/// ファイル一覧（files=1）とは別エンドポイントにしてある。git を叩くので失敗しても
/// ファイル一覧の取得を巻き込まない（その場合パレットは並べ替えなしで普通に動く）。
///
/// パスは `?files=1` と同じ識別子（絶対パス）。⌘P は 2 つの一覧を突き合わせるので、
/// 片方だけ形が違うとバッジが一生付かず、並べ替えも効かない。
fn handle_changed(root_dir: &Path) -> Response {
    let items: Vec<String> = crate::diff::changed_files(root_dir)
        .iter()
        .map(|(path, add, del)| {
            format!(r#"{{"path":{},"add":{},"del":{}}}"#, json_string(path), add, del)
        })
        .collect();
    let body = format!(r#"{{"changed":[{}]}}"#, items.join(","));
    ok_response("application/json; charset=utf-8", body.into_bytes())
}

/// URL パス（`/docs/fig.png`）を root 配下の実ファイルへ畳む。
///
/// **識別子ではなく URL の関門**。識別子は [`id_to_path`] が受ける。こちらを残して
/// あるのは、root の中から外へ出る道が 2 つあるため——iframe 内の html が組んだ
/// `../` と、root の中にある root の外を指すシンボリックリンク。`canonicalize` して
/// から `starts_with` で見るので、どちらもここで 404 になる。
///
/// 結果として、そのシンボリックリンクは `?file=` なら本文として開けるのに、画像
/// としては引けない。非対称だが、URL の側を緩めると `/__abs/` を置いた意味
/// （root の外は「外だと分かる形」で配る）が消えるので、こちらに寄せてある。
fn safe_join(canonical_root: &Path, rel: &str) -> Option<PathBuf> {
    // 本物の親ディレクトリ参照（`..` パス要素）だけを拒否し、単に `..` を部分
    // 文字列として含むだけのファイル名（例: `my..file.md`）は拒否しない。
    if Path::new(rel).components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return None;
    }
    let candidate = canonical_root.join(rel);
    let canonical = candidate.canonicalize().ok()?;
    if canonical.starts_with(canonical_root) {
        Some(canonical)
    } else {
        None
    }
}

/// ファイルの見せ方。**拡張子と中身だけで決まる、この 4 択が唯一の分類**。
///
/// 以前は「.md はレンダリング / .html は iframe / それ以外はソース / 非 UTF-8 は通知」
/// という同じ判断が main.rs・request.rs・folder.js の 7 箇所に独立して書かれており、
/// コメントで「揃える」と human に保証させていた（実際 .markdown がウォッチャから
/// 漏れる回帰が起きた）。新しい表示対象を足すときは、この enum と `classify_ext` /
/// `render_file` だけを触ればよい。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewKind {
    /// Markdown としてレンダリングする。
    Markdown,
    /// iframe（ミニブラウザ）で描画する。
    HtmlPage,
    /// 行番号つきのソースビューで見せる。
    Source,
    /// 非 UTF-8。中身を見せずに通知だけ出す。
    Binary,
}

/// 通常表示がレンダリング結果になる拡張子。`raw` トグルが意味を持つ対象でもある。
/// JS 側（folder.js の `isRenderablePath`）へは起動時にこの配列をそのまま注入するので、
/// **拡張子の定義元はここ 1 箇所**。
pub const RENDERABLE_EXT: &[&str] = &["md", "markdown", "html", "htm"];

fn ext_lower(path: &Path) -> Option<String> {
    path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase())
}

/// 中身を読む前の分類。`Binary` は返さない（中身を見ないと判らないため）。
/// ウォッチャの対象判定や `raw` の可否など、ファイルを開かずに決めたい場面で使う。
pub fn classify_ext(path: &Path) -> ViewKind {
    match ext_lower(path).as_deref() {
        Some("md" | "markdown") => ViewKind::Markdown,
        Some("html" | "htm") => ViewKind::HtmlPage,
        _ => ViewKind::Source,
    }
}

/// 通常表示がレンダリング結果になるか（＝`RENDERABLE_EXT` に載っているか）。
pub fn is_renderable(path: &Path) -> bool {
    matches!(classify_ext(path), ViewKind::Markdown | ViewKind::HtmlPage)
}

/// 表示のしかた。`Normal` は拡張子どおり、`RawSource` は raw トグル用に
/// md / html でも必ずソースとして見せる。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Normal,
    RawSource,
}

/// 1 ファイルを描画した結果。ページ全体にもフラグメントにも使えるよう、
/// **ラッパ（`.markdown-body`）を付けない中身だけ**を持つ。
pub struct RenderedFile {
    pub kind: ViewKind,
    /// 本文 HTML。
    pub html: String,
    /// `.markdown-body` に足す追加クラス（`""` / `"source-page"` / `"html-page"`）。
    pub body_class: &'static str,
}

/// 表示できない・読めないときの通知段落。文言とクラスをここに一本化する
/// （以前は同じ日本語が 4 箇所にあり、クラスも `binary-msg` と `diff-msg` に割れていた。
/// 前者は CSS 規則が無く、素のままの段落として出ていた）。
pub fn notice_html(msg: &str) -> String {
    format!(r#"<p class="md-notice">{}</p>"#, html_escape(msg))
}

fn binary_notice(path: &Path) -> String {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    notice_html(&format!("バイナリファイルは表示できません: {}", name))
}

/// ファイルを読んで本文 HTML を組む。**すべての表示経路（`?file=` / `?raw=` /
/// md の直開き / `--html` ダンプ）がここを通る。**
///
/// `root` は配信ルート。相対 `src` / `href` の書き換え先 URL と、html を iframe 描画
/// するときの `src` をここから組む（[`crate::urlpath`] 参照）。相対パスの基準は root
/// ではなく `path` の親であることに注意（root 固定だと `docs/a.md` の `fig.png` が
/// root 直下を引きに行く）。
/// 読めなければ None（404 にするか通知を出すかは呼び出し側が決める）。
///
/// `policy` は起動時に決めた CSP。md の描画（[`DocBase`]）まで届ける。
pub fn render_file(path: &Path, root: &Path, mode: ViewMode, policy: Policy) -> Option<RenderedFile> {
    let kind = match mode {
        ViewMode::RawSource => ViewKind::Source,
        ViewMode::Normal => classify_ext(path),
    };

    // html の iframe 描画だけは中身を読まない（描くのは WebView 側）。
    if kind == ViewKind::HtmlPage {
        return Some(RenderedFile {
            kind,
            html: render_html_iframe(&asset_url(root, path), &display_id(root, &file_id(path))),
            body_class: "html-page",
        });
    }

    let text = match read_regular_string(path, TEXT_MAX_BYTES) {
        Ok(Some(text)) => text,
        // 非 UTF-8 と大きすぎるものは source-page 扱いに揃える。raw トグルの可否判定（JS 側は
        // source-page の有無で見る）が経路によってブレないようにするため。
        Ok(None) => {
            return Some(RenderedFile {
                kind: ViewKind::Binary,
                html: binary_notice(path),
                body_class: "source-page",
            })
        }
        Err(ReadError::TooLarge(size)) => {
            return Some(RenderedFile {
                kind: ViewKind::Binary,
                html: notice_html(&too_large_message(path, size, TEXT_MAX_BYTES)),
                body_class: "source-page",
            })
        }
        Err(_) => return None,
    };

    Some(match kind {
        ViewKind::Markdown => {
            let dir = path.parent().unwrap_or(root);
            let (fm_pairs, body) = parse_frontmatter(&text);
            // 行番号はファイルの行に揃える（フロントマターぶんを足す）。raw 表示（⌘R）の
            // 行番号や貼り付け先の file:line と一致させるため。
            let offset = crate::html::body_line_offset(&text, body);
            RenderedFile {
                kind,
                // 単独行ファイルリンクの相対パスは、その md ファイルがある場所を基準に解決する。
                html: format!(
                    "{}{}",
                    render_frontmatter_html(&fm_pairs, offset),
                    render_body_in(body, Some(&DocBase::new(dir, root).with_policy(policy)), offset)
                ),
                body_class: "",
            }
        }
        _ => RenderedFile {
            kind: ViewKind::Source,
            html: source_view_html(path, &text),
            body_class: "source-page",
        },
    })
}

/// html ファイルを iframe（ミニブラウザ）で描画するフラグメント（iframe 要素のみ）。
/// `url` は [`asset_url`] が組んだ絶対 URL パス。`src` を同一スキームのファイル URL に
/// することで、iframe 内の相対リンク・画像・CSS がその html の場所を基準に解決される。
/// root の外の html も `/__abs/` 配下で実パスの階層を保つので、同じ理屈で通る。
/// sandbox は付けない（同一オリジンのまま、親が外から ⌘F・コメント・選択コピーを効かせるため）。
/// 中の script は、配る側が付けるヘッダの CSP で止まる（設定で JS を動かしたときだけ動く）。
pub fn render_html_iframe(url: &str, title: &str) -> String {
    format!(
        r#"<iframe class="html-frame" src="{src}" title="{title}" referrerpolicy="no-referrer"></iframe>"#,
        src = attr_escape(url),
        // title は属性値なのでクォートも潰す attr_escape を使う（html_escape は " を素通しし、
        // " 入りファイル名で親の信頼ドキュメントへ属性注入できてしまう）。
        title = attr_escape(title),
    )
}

/// このサイズ / 行数を超えるソースは hljs のハイライトを切る（プレーン表示）。
/// 巨大ファイルを全文同期ハイライトするとメインスレッドが数百 ms 凍結し、
/// `<code>` が数十万ノードに膨張して検索まで実質使用不能になるのを避けるため。
/// VSCode の largeFileOptimizations と同じ割り切り（大ファイルは色なし）。
const HIGHLIGHT_MAX_BYTES: usize = 1_000_000;
const HIGHLIGHT_MAX_LINES: usize = 10_000;

/// 生ソースを VSCode 風のソースビュー（ファイル名バー + 行番号ガター + コード）にする。
/// 行番号ガターはクライアント側（MdCommon.addLineNumbers）が .source-main に後付けする。
pub fn source_view_html(file_path: &Path, content: &str) -> String {
    let lang = extension_to_hljs_lang(file_path);
    let fname = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    // 閾値超過なら hljs をスキップさせる。`nohighlight` は hljs の noHighlightRe に
    // マッチするため highlightAll/highlightElement 双方が処理を飛ばし、<code> が
    // 1 テキストノードのまま残る（凍結・ノード爆発・検索激重を一括で回避）。
    // 行数は改行数で近似する（末尾改行の有無で ±1 ブレるがソフト閾値なので許容）。
    // バイト側と演算子を `>` で揃える。
    let too_big = content.len() > HIGHLIGHT_MAX_BYTES
        || content.bytes().filter(|&b| b == b'\n').count() > HIGHLIGHT_MAX_LINES;
    let code_class = if too_big {
        "nohighlight".to_string()
    } else {
        format!("language-{}", lang)
    };
    let label = if too_big {
        format!("{} · 大ファイルのためハイライト無効", lang_label(lang))
    } else {
        lang_label(lang)
    };
    format!(
        r#"<div class="source-view"><div class="source-titlebar"><span class="source-fname">{fname}</span><span class="source-lang">{label}</span></div><div class="source-main"><pre><code class="{code_class}">{code}</code></pre></div></div>"#,
        fname = html_escape(fname),
        label = html_escape(&label),
        code_class = code_class,
        code = html_escape(content),
    )
}

/// hljs の言語 ID をファイル名バー右端に出す表示名にする（"rust" → "Rust"）。
/// 頭文字を大文字にするだけでは崩れる略語・記号入りの言語名は個別に対応する。
fn lang_label(hljs_lang: &str) -> String {
    match hljs_lang {
        "plaintext" => return "Text".to_string(),
        "cpp" => return "C++".to_string(),
        "csharp" => return "C#".to_string(),
        "javascript" => return "JavaScript".to_string(),
        "typescript" => return "TypeScript".to_string(),
        "xml" => return "XML".to_string(),
        "css" => return "CSS".to_string(),
        "scss" => return "SCSS".to_string(),
        "sql" => return "SQL".to_string(),
        "json" => return "JSON".to_string(),
        "yaml" => return "YAML".to_string(),
        "toml" => return "TOML".to_string(),
        "php" => return "PHP".to_string(),
        _ => {}
    }
    let mut chars = hljs_lang.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn serve_builtin_lib(name: &str) -> Response {
    let Some((_, js)) = BUILTIN_LIBS.iter().find(|(n, _)| *n == name) else {
        return not_found_response();
    };
    ok_response("application/javascript; charset=utf-8", js.as_bytes().to_vec())
}

/// ツリーの 2 つの経路（`?dir=` と `?has_md=`）が見てよいディレクトリ。
///
/// 同じ入力に同じ挙動を返す、を人力のコメントではなく 1 つの関数で担保する。
/// 受けるのは識別子だけ（root 自身も識別子で名指す）。root の外とディレクトリで
/// ないものは None（＝ 404）。
///
/// root の外を断るのはセキュリティの境界ではない（`?file=` も `/__abs/` も外を開ける）。
/// ツリーは root を見せる部品だ、という表示上の取り決めを 1 か所で守っているだけ。
fn resolve_tree_dir(id: &str, root_dir: &Path) -> Option<PathBuf> {
    id_to_path(id).filter(|p| p.is_dir() && p.starts_with(root_dir))
}

fn handle_dir(id: &str, root_dir: &Path) -> Response {
    match resolve_tree_dir(id, root_dir) {
        Some(dir) => ok_response("application/json; charset=utf-8", list_dir_json(&dir)),
        None => not_found_response(),
    }
}

/// URL パス → 実ファイル。`/__abs/` 配下は root の外の実パスをそのまま指す
/// （画像も html も、root の外にあるものはこちらを通る）。それ以外は root 相対で、
/// `safe_join` が root の外へ出るものを弾く。
///
/// `/__abs/` を置くと、iframe で描画している html の JS が同一オリジンのまま
/// root の外のファイルを読めるようになる。それでも置いているのは、`../assets/fig.png`
/// のような日常的な相対参照を表示するのに他の道が無いため（開くファイルを絞っても、
/// 画像は結局 root の外を引く）。html の JS は既定では CSP で止まるので、これを悪用できるのは
/// 設定で文書の JS を動かしたときだけになる。
fn asset_path(url_path: &str, root_dir: &Path) -> Option<PathBuf> {
    match url_path.strip_prefix(ABS_PREFIX) {
        Some(rest) => resolve_abs(PathBuf::from(format!("/{}", rest))),
        None => safe_join(root_dir, url_path.strip_prefix('/').unwrap_or(url_path)),
    }
}

/// 実ファイルの配信。返す kind は、md の 1 枚ページと `.html` が [`Kind::Doc`]、
/// それ以外（画像・CSS・404 など）が [`Kind::Other`]。
///
/// 配り方は要求された URL の分類で決め、URL と実体（canonicalize した後）の分類が
/// 食い違えば 404 にする。`a.png` が `evil.html` を指すシンボリックリンクのとき、
/// 実体の側で配ると html のページとして（設定で JS を動かしていれば script ごと）
/// 開いてしまう。逆に `a.html` が別の種類を指すときも、`Doc` として緩めた指定で配らない。
fn handle_asset(ctx: &RequestContext, url_path: &str, headers: &HeaderMap) -> (Response, Kind) {
    let root_dir = ctx.root();
    let Some(file_path) = asset_path(url_path, &root_dir) else { return (not_found_response(), Kind::Other) };
    let kind = classify_ext(&file_path);
    if classify_ext(Path::new(url_path)) != kind {
        return (not_found_response(), Kind::Other);
    }
    match kind {
        // md を直接開いた場合はページとして描画する（本来のページと同じ経路）。
        // アプリの中でこのページが出るのは、`.html` や md の本文の iframe などが `.md` を
        // 指したときだけ（サブフレーム）。`.html` と同じ `Doc` で配るので、既定では
        // 色付けや図の script も止まる。
        ViewKind::Markdown => {
            let title = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("Markdown Preview");
            let Some(r) = render_file(&file_path, &root_dir, ViewMode::Normal, ctx.policy) else {
                return (not_found_response(), Kind::Other);
            };
            let page = build_html(
                &r.html,
                title,
                &ctx.theme_css(),
                &ctx.custom_css,
                r.body_class,
                &ctx.policy,
                &ctx.lib_origin,
            );
            (ok_response("text/html; charset=utf-8", page.into_bytes()), Kind::Doc)
        }
        // iframe に配信する html には行の錨（`inject_src_lines`）を刻む。
        // style-gate（`inject_style_gate`）は文書の JS を動かす設定のときだけ足す。止めている
        // ときは先に走る JS がいないので要らず、足すと gate 自身が CSP に止められる。
        // 順序はどちらでもよい（差し込む文字列が互いのパターンを含まず、改行も足さない）。
        ViewKind::HtmlPage => {
            let Ok(bytes) = read_regular(&file_path, TEXT_MAX_BYTES) else {
                return (not_found_response(), Kind::Other);
            };
            let bytes = inject_src_lines(bytes);
            let bytes = if ctx.policy.trusted { inject_style_gate(bytes) } else { bytes };
            (ok_response("text/html; charset=utf-8", bytes), Kind::Doc)
        }
        // 画像・CSS・フォントなど。iframe 内の html から参照されるサブリソースを含む。
        _ => (serve_file(&file_path, headers), Kind::Other),
    }
}

/// 動画・音声の `Range` 要求に返す 1 回ぶんの上限。要求がこれより広ければ（`bytes=0-` の
/// ような開いた形を含む）頭からこの大きさで切って返し、続きはプレーヤーが取り直す。
const RANGE_CHUNK_MAX: u64 = 8 * 1024 * 1024;

fn is_media(mime: &str) -> bool {
    mime.starts_with("video/") || mime.starts_with("audio/")
}

/// 画像・動画・PDF・CSS などをそのまま返す。動画と音声は `Range` を受けて部分だけを読む。
///
/// 全体を返すときは [`ASSET_MAX_BYTES`] までしか読まない（全量をメモリに載せるため）。
/// 部分を返すときは上限を掛けない。読むのは要求された範囲（最大 [`RANGE_CHUNK_MAX`]）だけで、
/// 256 MB を超える手元の動画もこちらで出る。
fn serve_file(path: &Path, headers: &HeaderMap) -> Response {
    let mime = guess_mime(path);
    if is_media(mime) {
        if let Some(range) = headers.get("Range").and_then(|v| v.to_str().ok()) {
            if let Some(resp) = serve_range(path, mime, range) {
                return resp;
            }
        }
    }
    let Ok(bytes) = read_regular(path, ASSET_MAX_BYTES) else { return not_found_response() };
    let resp = ok_response(mime, bytes);
    if is_media(mime) {
        // 部分で取り直せることを伝える。プレーヤーはこれを見てシークに Range を使う。
        with_header(resp, "Accept-Ranges", "bytes")
    } else {
        resp
    }
}

fn with_header(mut resp: Response, name: &'static str, value: &str) -> Response {
    if let Ok(v) = wry::http::HeaderValue::from_str(value) {
        resp.headers_mut().insert(name, v);
    }
    resp
}

/// `Range: bytes=…` の解釈。
#[derive(Debug, PartialEq, Eq)]
enum ByteRange {
    /// 返す範囲（両端を含む）。
    Part(u64, u64),
    /// 範囲がファイルの外（416）。
    Unsatisfiable,
}

/// 1 つの範囲だけを受ける。読めない書き方と複数の範囲は `None`（Range を無視して全体を
/// 返す。RFC 9110 が許す扱い）。
fn parse_range(header: &str, len: u64) -> Option<ByteRange> {
    let spec = header.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let (start, end) = if a.is_empty() {
        // `bytes=-N`: 末尾の N バイト。
        let n: u64 = b.parse().ok()?;
        if n == 0 || len == 0 {
            return Some(ByteRange::Unsatisfiable);
        }
        (len.saturating_sub(n), len - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() { u64::MAX } else { b.parse().ok()? };
        if end < start {
            return None;
        }
        if start >= len {
            return Some(ByteRange::Unsatisfiable);
        }
        (start, end.min(len - 1))
    };
    let end = end.min(start + RANGE_CHUNK_MAX - 1);
    Some(ByteRange::Part(start, end))
}

/// 206（または 416）を返す。開けないときは 404。`Range` を解釈できないときは `None` で、
/// 呼び出し側が全体を返す。
fn serve_range(path: &Path, mime: &str, header: &str) -> Option<Response> {
    use std::io::{Read, Seek, SeekFrom};
    // 開くときの大きさの上限は掛けない。読むのは下で切った範囲だけ。
    let Ok((mut file, len)) = open_regular(path, u64::MAX) else { return Some(not_found_response()) };
    let (start, end) = match parse_range(header, len)? {
        ByteRange::Part(s, e) => (s, e),
        ByteRange::Unsatisfiable => {
            let resp = wry::http::Response::builder()
                .status(416)
                .header(NO_STORE.0, NO_STORE.1)
                .header("Content-Range", format!("bytes */{len}"))
                .body(Cow::Borrowed(b"" as &[u8]))
                .unwrap();
            return Some(resp);
        }
    };
    let want = end - start + 1;
    let mut buf = Vec::with_capacity(want as usize);
    if file.seek(SeekFrom::Start(start)).is_err() || (&mut file).take(want).read_to_end(&mut buf).is_err() {
        return Some(not_found_response());
    }
    // 開いた後に縮んだファイルでも、実際に読めたぶんだけを名乗る。
    if buf.is_empty() {
        return Some(not_found_response());
    }
    let end = start + buf.len() as u64 - 1;
    let resp = wry::http::Response::builder()
        .status(206)
        .header("Content-Type", mime)
        .header(NO_STORE.0, NO_STORE.1)
        .header("Accept-Ranges", "bytes")
        .header("Content-Range", format!("bytes {start}-{end}/{len}"))
        .header("Content-Length", buf.len().to_string())
        .body(Cow::Owned(buf))
        .unwrap();
    Some(resp)
}

/// ASCII パターンを大文字小文字無視で探し、元バイト列での開始位置を返す。
fn find_ci_ascii(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len())
        .find(|&i| hay[i..i + needle.len()].iter().zip(needle).all(|(a, b)| a.eq_ignore_ascii_case(b)))
}

/// `hay[i..]` が ASCII パターンで（大文字小文字無視で）始まるか。
fn starts_ci_at(hay: &[u8], i: usize, needle: &[u8]) -> bool {
    i + needle.len() <= hay.len()
        && hay[i..i + needle.len()].iter().zip(needle).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// 本物の `</head>` の位置を返す。中身をタグとして読まない区間（`<script>` / `<style>` /
/// `<title>` などとコメント）はスキップするので、そこに現れる文字列 `</head>` を誤検出
/// しない（誤検出して script 内へ注入すると、注入した `</script>` がページの script を
/// 途中で閉じて壊すため）。見つからなければ None。
///
/// 走査は `skip_opaque` に寄せてある。かつてはここが独自に `<script` と `<!--` だけを
/// 見ていたが、`</script >`（名前の後の空白）で抜けられず、`<title></head></title>` では
/// title の中へ gate を入れていた。同じ仕事をする走査を 2 つ持つと、片方だけ直したときに
/// 配信の 2 段（行の錨と gate）が違う世界を見ることになる。
fn find_head_close(hay: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < hay.len() {
        if let Some(end) = skip_opaque(hay, i) {
            // 閉じられていない script 等は末尾までスキップされるので、ここで打ち切られる。
            i = end;
            continue;
        }
        if starts_ci_at(hay, i, b"</head>") {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// html の `</head>` 直前へ、パーサーブロッキングな空 script を1つ挿入する。
///
/// なぜ必要か: `<script>` を `<link rel=stylesheet>` より前に置くページ（例: SimpleCov の
/// カバレッジレポート）は、CSS 適用前にページ初期化(`$(document).ready`)が走ると、まだ効いて
/// いない `.hide{display:none}` を見て「もう表示されている」と誤判定し、本体を表示する処理が
/// 空振りする。その後 CSS が適用されて本体が隠れ、白紙/黒画面のまま止まる。custom scheme の
/// 配信タイミングのばらつきで CSS が遅れると顕在化する「読み込み順レース」。
///
/// 対策: `</head>` 直前（＝head 内の全 stylesheet より後）に空 script を1つ挟むと、
/// 「先行する stylesheet が適用されるまで script 実行＝ページ初期化を待つ」というブラウザ標準の
/// 挙動が働き、CSS が必ずページ初期化より先に適用される。見た目は変えず、無害な1タグを足すだけ。
/// バイト列で処理するので文字コードに依存しない。`</head>` が無ければそのまま返す。
/// 注入位置は `find_head_close`（script/コメント内の擬似 `</head>` を避ける）で決める。
fn inject_style_gate(bytes: Vec<u8>) -> Vec<u8> {
    const GATE: &[u8] = b"<script>/*md:style-gate*/void 0</script>";
    match find_head_close(&bytes) {
        Some(pos) => {
            let mut out = Vec::with_capacity(bytes.len() + GATE.len());
            out.extend_from_slice(&bytes[..pos]);
            out.extend_from_slice(GATE);
            out.extend_from_slice(&bytes[pos..]);
            out
        }
        None => bytes,
    }
}

/// 刻むブロック要素がこの数を超える html には、1 つも刻まない。属性を差し込むぶん配信
/// バイトが膨らむ上、受け取った側（`comment.js`）は本文が差し替わるたびにユニットを全部
/// 走査する。刻まなければ錨が 1 つも無い表示のままなので、`comment.js` は「付けられない」
/// 案内に落ちる（壊れはしない）。
///
/// 数は実測で決めた。5 万ユニット・コメント 30 件のページで、モードに入るのが 70ms 前後、
/// 本文が差し替わるたびの貼り直しが 17ms、ドラッグ中の mousemove 1 回が 0.7ms ほど
/// （どれもユニット数にほぼ比例）。生成ツールが出すレポートは、畳んだ表だけで 1 万セルを
/// 超えることがある。
///
/// ファイルのバイト数では測らない。どちらの心配も刻む要素の数で決まるので、`<script
/// type="application/json">` に大きなデータを埋め込んだだけのページ（要素は数千個）まで
/// 付けられなくなる。途中で止めて前半だけ刻むこともしない——後半だけ黙って付けられない
/// ページになり、「付けられない」案内も出ない。
const STAMP_MAX_UNITS: usize = 50_000;

/// 行を刻む対象。**ブロック要素だけ**に絞る。`div` や `span` を入れてはいけない
/// ——`closest('[data-src-line]')` が最内の要素を返して単語 1 個にコメントが付き、
/// レンジの引用が `<body>` 1 個に畳まれ、ユニットの走査が 1 万件級になる。
/// 「浅く縦に並ぶユニット列」という md 側の前提を再現できる粒度がここ。
const BLOCK_TAGS: &[&[u8]] = &[
    b"h1", b"h2", b"h3", b"h4", b"h5", b"h6", b"p", b"li", b"tr", b"td", b"th",
    b"blockquote", b"pre", b"figure", b"figcaption", b"dt", b"dd", b"details", b"summary",
];

/// 中身をタグとして読まない要素。ここに現れる `<p>` はタグではないので、刻むと本文に
/// 属性文字列がそのまま見えてしまう。
///
/// HTML 仕様の raw text にはこのほか `iframe` / `noembed` / `noframes` / `noscript` も
/// あるが入れない——どれも**対応ブラウザでは中身を描画しない**フォールバック用なので、
/// 刻んでも誰の目にも触れないし、錨として掴めても行き先が無い。入れる基準は
/// 「中身が画面に出るか」で、`textarea` と `xmp` / `plaintext` がそれに当たる。
const OPAQUE_TAGS: &[(&[u8], &[u8])] = &[
    (b"<script", b"</script"),
    (b"<style", b"</style"),
    (b"<textarea", b"</textarea"),
    (b"<title", b"</title"),
    (b"<xmp", b"</xmp"),
    // 閉じタグを持たない（以降すべてがプレーンテキストになる）。見つからないので
    // 下の「閉じられていなければ末尾まで」にそのまま乗る。
    (b"<plaintext", b"</plaintext"),
];

/// `i` から始まる「中身を読まない」区間の終端（直後の位置）を返す。閉じられていなければ
/// 末尾まで——安全側に倒して、閉じ忘れたページの残り全部を素通しにする。
///
/// SVG / MathML の中は見ていない。あそこの `<title>` は RCDATA ではなく普通の要素なので
/// `<title/>` が本当に自己終了するが、ここは閉じタグを探して見つけられず、以降を全部
/// 素通しにする（錨が減るだけで配信物は壊れない）。区別するには要素の入れ子を追って
/// foreign content に居るかを知る必要があり、バイト走査のまま扱える範囲を超える。
fn skip_opaque(bytes: &[u8], i: usize) -> Option<usize> {
    if starts_ci_at(bytes, i, b"<!--") {
        return Some(match find_ci_ascii(&bytes[i..], b"-->") {
            Some(rel) => i + rel + b"-->".len(),
            None => bytes.len(),
        });
    }
    for (open, close) in OPAQUE_TAGS {
        if !starts_ci_at(bytes, i, open) {
            continue;
        }
        // `<script` と `<scripting` を分ける（開きタグはここで区切られる）。
        let after = i + open.len();
        if !bytes.get(after).map_or(true, |&c| is_tag_delim(c)) {
            continue;
        }
        return Some(find_close_tag(bytes, after, close).unwrap_or(bytes.len()));
    }
    None
}

/// `</script` のような閉じタグ名を探し、そのタグの終端（`>` の直後）を返す。
///
/// `</script>` という並びを丸ごと探すのでは足りない。ブラウザは名前の後の空白も許すので、
/// `</script >` や `</script\n>` で閉じているページだと次の本物の `</script>` まで
/// 素通しになり、その間のブロック要素が刻まれないまま落ちる。
fn find_close_tag(bytes: &[u8], from: usize, name: &[u8]) -> Option<usize> {
    (from..bytes.len()).find(|&i| {
        starts_ci_at(bytes, i, name)
            && bytes.get(i + name.len()).map_or(true, |&c| is_tag_delim(c))
    })
    .map(|i| tag_end(bytes, i))
}

fn is_tag_delim(c: u8) -> bool {
    matches!(c, b' ' | b'>' | b'/' | b'\t' | b'\n' | b'\r')
}

/// `i`（`<`）がタグの始まりか。HTML のトークナイザが「タグ開始」と見なすのは英字・`/`・
/// `!`・`?` が続くときだけで、`a < b` や `5<6` の `<` はただの文字として本文に残る。
fn is_tag_start(bytes: &[u8], i: usize) -> bool {
    bytes.get(i + 1).map_or(false, |&c| {
        c.is_ascii_alphabetic() || c == b'/' || c == b'!' || c == b'?'
    })
}

/// `i`（`<`）から始まるタグの終端（`>` の直後）を返す。閉じられていなければ末尾。
///
/// 引用符の中の `>` ではタグを閉じない。ここを見ないと `data-tpl="<li>x</li>"` のような
/// **属性値の中身を走査してしまい**、そこを開きタグと誤認して `data-src-line="N"` を
/// 差し込む。差し込む文字列に `"` が入っているので属性値がそこで閉じ、タグごと壊れる
/// （Bootstrap の `data-bs-content`、Alpine / Vue のインラインテンプレートで実在する書き方）。
fn tag_end(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    let mut quote = 0u8;
    // 直前の非空白が `=` か。引用が始まるのは属性値の先頭だけなので、そこだけ見る
    // ——タグの中のどこの `'` でも引用扱いにすると、`<p title=Bob's>` のような引用符無しの
    // 属性値に含まれるアポストロフィで次の `'` か EOF まで飲み込み、その間のブロック要素が
    // 刻まれないまま落ちる。
    let mut after_eq = false;
    while j < bytes.len() {
        let c = bytes[j];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if (c == b'"' || c == b'\'') && after_eq {
            quote = c;
        } else if c == b'>' {
            return j + 1;
        }
        if !c.is_ascii_whitespace() {
            after_eq = c == b'=';
        }
        j += 1;
    }
    bytes.len()
}

/// `i`（`<`）から始まるのがブロック要素の開きタグなら、タグ名の直後の位置を返す。
/// 属性はそこへ差し込む。閉じタグ（`</p>`）・宣言（`<!DOCTYPE>`）・対象外のタグは None。
fn block_tag_end(bytes: &[u8], i: usize) -> Option<usize> {
    let start = i + 1;
    let mut j = start;
    while j < bytes.len() && bytes[j].is_ascii_alphanumeric() {
        j += 1;
    }
    if j == start {
        return None;
    }
    // タグ名が区切りで終わっていること。`<p-custom>` のようなカスタム要素を `<p>` と
    // 取り違えない（`-` で止まった時点で区切りではないので弾ける）。
    if !bytes.get(j).map_or(false, |&c| is_tag_delim(c)) {
        return None;
    }
    let name = &bytes[start..j];
    if BLOCK_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name)) {
        Some(j)
    } else {
        None
    }
}

/// iframe に配る html のブロック要素へ `data-src-line` を刻む。これが入ると iframe の
/// 中の要素が md の段落や `<li>` と同じ「ユニット」になり、コメントのデータ構造
/// （`file` + `startLine` + `endLine` + `quote`）を変えずに html へ広げられる。
///
/// なぜ属性か: 「N 番目の開始タグ = DOM の N 番目の要素」という対応表を別に持つ案は、
/// パーサが構造を作り替える（`<tbody>` の暗黙挿入、入れ子の修復）ので**表のあるページで
/// 静かにズレる**。属性なら要素に付いて回るし、JS が後から生成した DOM も最寄りの祖先の
/// 行へ落とせる。
///
/// 同じ行に 2 つ以上のブロック要素がある（改行を入れずに出力された html）ときは、
/// 2 つ目から `data-src-nth="K"`（その行で K 番目）も足す。行番号だけだと 1 行に
/// 並んだ要素を見分けられず、行の途中の見出しにコメントしても行の先頭の要素に付く（#90）。
/// 1 つ目には付けない——1 行 1 要素の普通のページは配信物が今までと変わらない。
///
/// なぜ「何番目か」か: 行の中のバイト位置だと、同じ行の前の文字を 1 文字直すだけで
/// ずれる。番号なら、同じ行の前にブロック要素が増減したときだけずれる。JS が受け取った
/// DOM で同じ行のユニットを数え直す案は採らない——上の対応表の案と同じで、パーサの
/// 組み替え（表の中に書いた `<p>` が表の前へ出される）で DOM の順がソースの順と食い違う。
///
/// `<template>` の中身のように DOM に入らない要素にも番号を振るので、番号は飛ぶことがある。
/// JS 側は「次の番号があるか」で行の終わりを判定してはいけない。
///
/// バイト列で処理するので文字コードに依存しない（`inject_style_gate` と同じ筋）。
fn inject_src_lines(bytes: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 16);
    let mut stamped = 0usize;
    let mut line = 1usize;
    // 直前に刻んだ行と、その行で刻んだ数。行は増える一方なので 1 組で足りる。
    let mut nth_line = 0usize;
    let mut nth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'<' {
            if b == b'\n' {
                line += 1;
            }
            out.push(b);
            i += 1;
            continue;
        }
        if let Some(end) = skip_opaque(&bytes, i) {
            line += bytes[i..end].iter().filter(|&&c| c == b'\n').count();
            out.extend_from_slice(&bytes[i..end]);
            i = end;
            continue;
        }
        // タグは丸ごと読み切ってから出す。中を 1 バイトずつ辿ると属性値の中の `<p>` まで
        // 拾ってしまう（`tag_end` の Why not を参照）。
        if !is_tag_start(&bytes, i) {
            out.push(b);
            i += 1;
            continue;
        }
        let end = tag_end(&bytes, i);
        match block_tag_end(&bytes, i) {
            // 属性は**タグ名の直後**へ入れる。末尾（`>` の手前）に置くと、閉じていない
            // 引用符や `/` の付いた自己終了タグで属性の外へ落ちることがある。
            Some(name_end) => {
                stamped += 1;
                if stamped > STAMP_MAX_UNITS {
                    return bytes;
                }
                out.extend_from_slice(&bytes[i..name_end]);
                out.extend_from_slice(format!(r#" data-src-line="{line}""#).as_bytes());
                if nth_line == line {
                    nth += 1;
                    out.extend_from_slice(format!(r#" data-src-nth="{nth}""#).as_bytes());
                } else {
                    nth_line = line;
                    nth = 1;
                }
                out.extend_from_slice(&bytes[name_end..end]);
            }
            None => out.extend_from_slice(&bytes[i..end]),
        }
        line += bytes[i..end].iter().filter(|&&c| c == b'\n').count();
        i = end;
    }
    out
}

/// カスタムプロトコルのハンドラが 1 リクエストを処理するのに必要なもの一式。
///
/// ハンドラは別スレッドで走る（`main.rs` 参照）ので、`Arc` で包んで共有できるよう
/// 参照ではなく所有した値で持つ。引数を 7 つ引き回していた頃と違い、配信に必要な
/// ものを足すときの変更がこの構造体の中だけで済む。
pub struct RequestContext {
    /// ツリーが見せる範囲の頂点。URL（`safe_join`）もここから出るものを拒否する。
    /// 識別子（`?file=`）は root の外も指せるので、これは配信の境界ではない。
    ///
    /// 実行中に動く（#34）。フォルダ移動はイベントループのスレッドから来て、
    /// リクエストは 1 本ずつ別スレッドで走るので、共有の可変にするしかない。
    root_dir: RwLock<PathBuf>,
    /// `/` で返す初期ページ。起動時に組み立て済みで、テーマの層だけが後から変わる
    /// （[`RequestContext::set_theme`]）。
    index_html: RwLock<Vec<u8>>,
    /// テーマの層（[`crate::theme::style_layer`]）。設定画面と `md theme` で変わる（#38）。
    theme_css: RwLock<String>,
    pub custom_css: String,
    /// 起動時に決めた CSP。初期ページの meta を組んだときと同じ値を渡すこと
    /// （meta とヘッダが別々の値を見ないように）。プロセスの間は変えない。
    pub policy: Policy,
    /// `/__lib/` を許す住所（[`crate::csp::meta`]）。md を直接開いた 1 枚ページの meta に使う。
    pub lib_origin: String,
}

impl RequestContext {
    /// `page` は初期ページ（`index_html`）を組んだときと同じものを渡す。CSS と CSP を
    /// 名前付きの欄で受けるのは、文字列の引数が並んで取り違えても型が通ってしまうから。
    pub fn new(root_dir: PathBuf, index_html: Vec<u8>, page: &crate::app_config::PageInputs) -> Self {
        RequestContext {
            root_dir: RwLock::new(root_dir),
            index_html: RwLock::new(index_html),
            theme_css: RwLock::new(page.theme_css.to_string()),
            custom_css: page.custom_css.to_string(),
            policy: page.policy,
            lib_origin: page.lib_origin.to_string(),
        }
    }

    pub fn index_html(&self) -> Vec<u8> {
        read_lock(&self.index_html).clone()
    }

    pub fn theme_css(&self) -> String {
        read_lock(&self.theme_css).clone()
    }

    /// テーマの層を差し替える。開いているページへの反映は呼び出し側が別に送る
    /// （[`crate::html::theme_script`]）。ここが持つのは**この後に配信するもの**。
    ///
    /// 初期ページの中の層も書き換える。ページが読み込み直されることは普段無いが、
    /// WebContent プロセスが落ちたときに WKWebView が勝手に読み込み直すので、
    /// そこで起動時のテーマへ巻き戻らないようにする。
    pub fn set_theme(&self, css: String) {
        let mut theme = write_lock(&self.theme_css);
        let mut index = write_lock(&self.index_html);
        let page = String::from_utf8_lossy(&index);
        *index = crate::html::swap_theme_style(&page, &theme, &css).into_bytes();
        *theme = css;
    }

    /// いまの root。**借りるのではなく複製して返す。**
    ///
    /// 1 リクエストは `?files=1` のようにミリ秒では終わらないものを含むので、
    /// ガードを持ったまま処理へ入ると、その間フォルダ移動が固まる。`PathBuf` 1 つの
    /// 複製のほうが安い。
    ///
    /// 毒（poison）の枝は**いまは到達しない**——`set_root` は `PathBuf` を代入する
    /// だけで、代入も drop もパニックしないため。それでも `unwrap` にしないのは、
    /// ここが落ちると窓ごと消えるのに対し、root は「いまどこを見ているか」でしかなく、
    /// 古い値で 1 リクエスト返すほうが安いから。
    pub fn root(&self) -> PathBuf {
        read_lock(&self.root_dir).clone()
    }

    pub fn set_root(&self, root: PathBuf) {
        *write_lock(&self.root_dir) = root;
    }
}

/// 毒を無視して読む。理由は [`RequestContext::root`] の doc。テーマも同じで、
/// 古い層で 1 リクエスト返す方が窓ごと落ちるより安い。
fn read_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// URL とクエリが指す処理。
///
/// 以前はクエリ文字列を `strip_prefix` で順番に舐めており、`file=` が `files=1` を
/// 拾わないことや `diff=1` を `diff=<rel>` より先に見ることが、**判定の順序**によって
/// 保たれていた（そのためのテストまであった）。キーで厳密に分けることで、
/// エンドポイントを足しても前方一致の衝突が起きえなくなる。
///
/// 対象を持つルートが載せているのは識別子（常に絶対パス）。以前は 1 枚もの表示用の
/// 「引数なし番兵」（`?body=1` など）もあったが、起動モードがフォルダ 1 本に
/// なったので指し方も 1 通りになった。
#[derive(Debug, PartialEq, Eq)]
enum Route<'a> {
    BuiltinLib(&'a str),
    Dir(String),
    HasMd(String),
    Files,
    Changed,
    /// 通常表示。
    View(String),
    /// raw（ソース）表示。
    Raw(String),
    Diff(String),
    DiffStat(String),
    /// 起動時に組み立てた初期ページ。クエリの無い `/` だけ。
    Index,
    /// 知らないクエリの付いた `/`。初期ページとして返すと、ヘッダの無い md の画面が
    /// 別の URL でも開けてしまう。
    NotFound,
    /// 画像・CSS・フォントなどの実ファイル配信。
    Asset(&'a str),
}

fn parse_route<'a>(url_path: &'a str, query: &str) -> Route<'a> {
    if let Some(name) = url_path.strip_prefix("/__lib/") {
        return Route::BuiltinLib(name);
    }
    // クエリは常に「キー=値」1 組。値は percent-encode されて届く。
    if let Some((key, value)) = query.split_once('=') {
        match key {
            "dir" => return Route::Dir(percent_decode(value)),
            "has_md" => return Route::HasMd(percent_decode(value)),
            "files" => return Route::Files,
            "changed" => return Route::Changed,
            "file" => return Route::View(percent_decode(value)),
            "raw" => return Route::Raw(percent_decode(value)),
            "diff" => return Route::Diff(percent_decode(value)),
            "diffstat" => return Route::DiffStat(percent_decode(value)),
            _ => {}
        }
    }
    if is_index(url_path, query) {
        return Route::Index;
    }
    if url_path == "/" {
        return Route::NotFound;
    }
    Route::Asset(url_path)
}

/// md の画面そのもの（クエリの無い `/`）を指す URL か。配る側（`parse_route`）と、
/// その画面へ入ってよいかを決める側が、同じ判定を使うための関数。
pub fn is_index(url_path: &str, query: &str) -> bool {
    url_path == "/" && query.is_empty()
}

/// 識別子を実ファイルへ解決する。**識別子とファイルの唯一の関門**で、
/// `?file=` / `?raw=` / `?diff=` / `?dir=` / メニューの IPC / 監視の追加登録が
/// 全部ここを通る。
///
/// 絶対パスでないものは弾く。root 相対を黙って受けると、root が動いたときに
/// 同じ文字列が別のファイルを指す（#33 が消したかった状態）。受けずに 404 にすれば、
/// 形の違う識別子を作った経路がその場で分かる。
///
/// `canonicalize` はここで済ませる。`/tmp` と `/private/tmp`、`$TMPDIR`、
/// symlink 経由のリポジトリが別物の識別子にならないのは、外から来たパスが
/// ここ（と `resolve_arg_path`）を通るため。
pub fn id_to_path(id: &str) -> Option<PathBuf> {
    if !id.starts_with('/') {
        return None;
    }
    resolve_abs(PathBuf::from(id))
}

/// 絶対パスを実体へ解決する。自動マウントの下は、解決する前（canonicalize がマウントを
/// 起こす）と後（シンボリックリンク越しに入った場合）の両方で断る。
fn resolve_abs(path: PathBuf) -> Option<PathBuf> {
    if is_automount_path(&path) {
        return None;
    }
    path.canonicalize().ok().filter(|p| !is_automount_path(p))
}

/// 本文 HTML をプレビュー枠ごと差し替えるフラグメントにして返す。
/// プレビュー枠の中身は `.markdown-body` ラッパから丸ごと入れ替わるので、
/// 記事側のクラス（ソース表示の `source-page` など）もここで付ける。
fn respond_fragment(body_class: &str, html: String) -> Response {
    let class = if body_class.is_empty() {
        "markdown-body".to_string()
    } else {
        format!("markdown-body {}", body_class)
    };
    let body = format!(r#"<div class="{}">{}</div>"#, class, html);
    ok_response("text/html; charset=utf-8", body.into_bytes())
}

fn serve_view(ctx: &RequestContext, id: &str, mode: ViewMode) -> Response {
    let Some(path) = id_to_path(id) else { return not_found_response() };
    let Some(r) = render_file(&path, &ctx.root(), mode, ctx.policy) else { return not_found_response() };
    respond_fragment(r.body_class, r.html)
}

/// diff はレンダリング結果ではなくソース差分なので、md / 非md を問わず全幅
/// （`source-page`）で出す。バイナリ・巨大ファイルは diff 側が中で弾く。
fn serve_diff(id: &str) -> Response {
    let Some(path) = id_to_path(id) else { return not_found_response() };
    respond_fragment("source-page", crate::diff::render_diff_inner(&path))
}

/// トグルボタンのバッジ用に、追加/削除行数だけを返す（軽量・非ブロッキング用途）。
fn serve_diffstat(id: &str) -> Response {
    let Some(path) = id_to_path(id) else { return not_found_response() };
    let (add, del) = crate::diff::diff_stat(&path);
    ok_response(
        "application/json; charset=utf-8",
        format!(r#"{{"add":{},"del":{}}}"#, add, del).into_bytes(),
    )
}

/// 1 リクエストを処理する。カスタムプロトコルのハンドラ・開発用サーバ・テストが
/// みなここを呼ぶ。
///
/// CSP のヘッダはここで付ける（[`crate::csp::header`]）。呼ぶ側で付けると、テストと
/// スナップショットと `examples/serve.rs` から見えない。`headers` はリクエストのヘッダで、
/// いまは動画・音声の `Range` にだけ使う。
pub fn handle_request(ctx: &RequestContext, url_path: &str, query: &str, headers: &HeaderMap) -> Response {
    let (resp, kind) = route(ctx, url_path, query, headers);
    with_csp(resp, crate::csp::header(&ctx.policy, kind).as_deref())
}

/// 応答に CSP のヘッダを付ける。`csp` が None（md の画面）なら何も足さない。
///
/// Why not ヘッダにできない値のときは付けずに返す: 守りの無い文書がそのまま開く。
/// 中身は固定の文字列から組むので起きないはずだが、起きたら空の 500 にして閉じる側に倒す。
fn with_csp(mut resp: Response, csp: Option<&str>) -> Response {
    let Some(csp) = csp else { return resp };
    let Ok(v) = HeaderValue::from_str(csp) else {
        return wry::http::Response::builder()
            .status(500)
            .header(NO_STORE.0, NO_STORE.1)
            .body(Cow::Borrowed(b"" as &[u8]))
            .unwrap();
    };
    resp.headers_mut().insert("Content-Security-Policy", v);
    resp.headers_mut().insert("X-Content-Type-Options", HeaderValue::from_static("nosniff"));
    resp
}

/// ルートごとの応答と、その種類。種類は `Route` で決め、既定は [`Kind::Other`]。
/// `Index` と `Doc` だけを明示で返す（`Doc` は [`handle_asset`] が決める）。
fn route(ctx: &RequestContext, url_path: &str, query: &str, headers: &HeaderMap) -> (Response, Kind) {
    let resp = match parse_route(url_path, query) {
        Route::BuiltinLib(name) => serve_builtin_lib(name),
        Route::Dir(id) => handle_dir(&id, &ctx.root()),
        Route::HasMd(id) => handle_has_md(&id, &ctx.root()),
        Route::Files => handle_files(&ctx.root()),
        Route::Changed => handle_changed(&ctx.root()),
        Route::View(id) => serve_view(ctx, &id, ViewMode::Normal),
        Route::Raw(id) => serve_view(ctx, &id, ViewMode::RawSource),
        Route::Diff(id) => serve_diff(&id),
        Route::DiffStat(id) => serve_diffstat(&id),
        Route::NotFound => not_found_response(),
        Route::Index => return (ok_response("text/html; charset=utf-8", ctx.index_html()), Kind::Index),
        Route::Asset(p) => return handle_asset(ctx, p, headers),
    };
    (resp, Kind::Other)
}

/// サイドバーのフォルダに「中に md がある」点を出すかの判定。
///
/// 返すのは `{"has_md":"yes"|"no"|"unknown"}`。**値は bool ではなく文字列**で、
/// JS では `"no"` も truthy になる。`if (data.has_md)` と書くと全フォルダに点が付く。
///
/// `handle_files` のように `reason` / `limit` は添えない。あちらは JS が数値入りの
/// 警告文を出すためだが、ここで JS がするのはクラスを足すか足さないかだけなので、
/// 渡しても表示するあてが無い。
fn handle_has_md(id: &str, root_dir: &Path) -> Response {
    match resolve_tree_dir(id, root_dir) {
        Some(dir) => {
            let md = match md_presence(&dir) {
                MdPresence::Yes => "yes",
                MdPresence::No => "no",
                MdPresence::Unknown => "unknown",
            };
            ok_response(
                "application/json; charset=utf-8",
                format!(r#"{{"has_md":"{}"}}"#, md).into_bytes(),
            )
        }
        None => not_found_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テーマを変えた後に配る初期ページと md の直開きが、新しいテーマの層を持つこと
    /// （#38）。フィールドを書き換えただけで、配る側が古い値を掴んでいる形を見逃さない。
    #[test]
    fn a_new_theme_is_served_from_then_on() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join("md-theme-swap-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "# a").unwrap();

        let index = crate::html::build_folder_html("t", "THEME_OLD", "", &Policy::default(), crate::csp::APP_ORIGIN).into_bytes();
        let ctx = RequestContext::new(
            dir.clone(),
            index,
            &crate::app_config::PageInputs { theme_css: "THEME_OLD", ..Default::default() },
        );
        let body = |path: &str| {
            String::from_utf8(handle_request(&ctx, path, "", &HeaderMap::new()).body().to_vec()).unwrap()
        };

        ctx.set_theme("THEME_NEW".to_string());

        let page = body("/");
        assert!(page.contains("THEME_NEW") && !page.contains("THEME_OLD"), "初期ページ");
        let doc = body("/a.md");
        assert!(doc.contains("THEME_NEW") && !doc.contains("THEME_OLD"), "md の直開き");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swapping_the_root_changes_what_the_tree_can_reach() {
        // #34。root は実行中に動くので、`RequestContext` を組んだ時点の値に
        // 引きずられないことを、配信の答えで確かめる（フィールドを読むだけだと
        // 「読む側が別の値を掴んでいる」形の壊れ方を見逃す）。
        let base = std::env::temp_dir().canonicalize().unwrap().join("md-root-swap-test");
        let inner = base.join("inner");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&inner).unwrap();

        let ctx = RequestContext::new(base.clone(), Vec::new(), &crate::app_config::PageInputs::default());
        let ask = |ctx: &RequestContext, dir: &Path| {
            handle_request(ctx, "/", &format!("dir={}", dir.to_string_lossy()), &HeaderMap::new()).status()
        };

        assert_eq!(ask(&ctx, &base), 200, "起動時の root は読める");
        assert_eq!(ask(&ctx, &inner), 200, "その配下も読める");

        ctx.set_root(inner.clone());

        assert_eq!(ask(&ctx, &inner), 200, "新しい root は読める");
        assert_eq!(ask(&ctx, &base), 404, "外に出た旧 root はもう読めない");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn every_response_forbids_disk_caching() {
        // 応答の生成口はこの 2 つだけ。どちらから出ても no-store が付く。
        let ok = ok_response("text/plain", b"hi".to_vec());
        assert_eq!(ok.headers().get("Cache-Control").unwrap(), "no-store");
        let nf = not_found_response();
        assert_eq!(nf.headers().get("Cache-Control").unwrap(), "no-store");
    }

    #[test]
    fn builtin_lib_served_for_known_names() {
        for (name, _) in BUILTIN_LIBS {
            let resp = serve_builtin_lib(name);
            assert_eq!(resp.status(), 200, "{name} should be 200");
            assert!(resp.body().len() > 100_000, "{name} body too small");
            assert!(resp.headers()["Content-Type"].to_str().unwrap().contains("javascript"));
        }
    }

    #[test]
    fn a_csp_that_cannot_be_a_header_turns_the_response_into_an_empty_500() {
        let resp = with_csp(ok_response("text/html; charset=utf-8", b"<p>doc</p>".to_vec()), Some("bad\nvalue"));
        assert_eq!(resp.status(), 500);
        assert!(resp.body().is_empty());
        assert!(resp.headers().get("Content-Security-Policy").is_none());
    }

    #[test]
    fn the_index_gets_no_csp_header_added() {
        let resp = with_csp(ok_response("text/html; charset=utf-8", b"x".to_vec()), None);
        assert_eq!(resp.status(), 200);
        assert!(resp.headers().get("Content-Security-Policy").is_none());
        assert!(resp.headers().get("X-Content-Type-Options").is_none());
    }

    #[test]
    fn only_the_bare_root_is_the_index() {
        assert!(is_index("/", ""));
        assert!(!is_index("/", "x=1"));
        assert!(!is_index("/", "file=%2Fa.md"));
        assert!(!is_index("/a.md", ""));
        assert!(!is_index("", ""));
    }

    #[test]
    fn builtin_lib_404_for_unknown() {
        assert_eq!(serve_builtin_lib("../secret.js").status(), 404);
        assert_eq!(serve_builtin_lib("nope.js").status(), 404);
    }

    #[test]
    fn html_mime_is_text_html() {
        assert_eq!(guess_mime(Path::new("a.html")), "text/html; charset=utf-8");
        // 大文字拡張子も html として配信する（判定側と揃える。揃わないと iframe が空白になる）。
        assert_eq!(guess_mime(Path::new("a.HTM")), "text/html; charset=utf-8");
        assert_eq!(guess_mime(Path::new("a.HTML")), "text/html; charset=utf-8");
        assert!(guess_mime(Path::new("a.css")).starts_with("text/css"));
        assert!(guess_mime(Path::new("a.js")).starts_with("text/javascript"));
    }

    #[test]
    fn html_iframe_title_escapes_quotes() {
        // " 入りファイル名で title 属性から脱出できないこと（親ドキュメントへの属性注入防止）。
        let frag = render_html_iframe("/ev%22il.html", r#"ev"il.html"#);
        assert!(!frag.contains(r#"title="ev"il"#), "title のクォートが素通し: {frag}");
        assert!(frag.contains("&quot;"), "title がエスケープされていない: {frag}");
    }

    #[test]
    fn classify_ext_is_case_insensitive() {
        use ViewKind::*;
        for (name, want) in [
            ("a.md", Markdown),
            ("a.MARKDOWN", Markdown),
            ("a.html", HtmlPage),
            ("a.HTM", HtmlPage),
            ("a.txt", Source),
            ("a.rs", Source),
            ("noext", Source),
        ] {
            assert_eq!(classify_ext(Path::new(name)), want, "{name}");
        }
        // RENDERABLE_EXT（JS 側へ注入する一覧）と判定が一致していること。
        for ext in RENDERABLE_EXT {
            assert!(is_renderable(Path::new(&format!("a.{ext}"))), "{ext}");
        }
        assert!(!is_renderable(Path::new("a.txt")));
    }

    #[test]
    fn binary_is_source_page_on_every_path() {
        // 非 UTF-8 は経路によらず source-page 扱い（JS 側の raw 可否判定がブレないように）。
        let dir = std::env::temp_dir().join(format!("md-binary-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("blob.bin");
        std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();

        for mode in [ViewMode::Normal, ViewMode::RawSource] {
            let r = render_file(&file, &dir, mode, Policy::default()).unwrap();
            assert_eq!(r.kind, ViewKind::Binary);
            assert_eq!(r.body_class, "source-page");
            assert!(r.html.contains("md-notice"), "{}", r.html);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_iframe_fragment_has_encoded_src() {
        let root = Path::new("/proj");
        let frag = render_html_iframe(&asset_url(root, Path::new("/proj/sub dir/page.html")), "sub dir/page.html");
        assert!(frag.contains(r#"class="html-frame""#), "{frag}");
        // 空白は %20、`/` は温存されていること。
        assert!(frag.contains(r#"src="/sub%20dir/page.html""#), "{frag}");
        // 引用符を割らない（属性脱出しない）こと。
        assert!(!frag.contains(r#"src="/sub dir"#), "{frag}");
        // root の外は /__abs/ 配下に、実パスの階層のまま出る。
        let out = render_html_iframe(&asset_url(root, Path::new("/other/page.html")), "/other/page.html");
        assert!(out.contains(r#"src="/__abs/other/page.html""#), "{out}");
    }

    #[test]
    fn style_gate_inserted_before_head_close() {
        let out = inject_style_gate(b"<html><head><link rel=stylesheet></HEAD><body>x</body></html>".to_vec());
        let s = String::from_utf8(out).unwrap();
        // gate は </head>（大文字小文字問わず）直前に入る。
        assert!(s.contains("<script>/*md:style-gate*/void 0</script></HEAD>"), "{s}");
        // stylesheet より後に入る（順序が逆転しない）。
        assert!(s.find("stylesheet").unwrap() < s.find("md:style-gate").unwrap(), "{s}");
    }

    #[test]
    fn style_gate_noop_without_head() {
        let src = b"<div>no head here</div>".to_vec();
        assert_eq!(inject_style_gate(src.clone()), src);
    }

    #[test]
    fn style_gate_skips_script_and_comment_pseudo_head() {
        // head 内の script 文字列やコメントに現れる "</head>" は無視し、本物の直前へ入れる。
        let src = br#"<head><script>var s="</head>";</script><!-- </head> --><link></head><body>x</body>"#.to_vec();
        let out = String::from_utf8(inject_style_gate(src)).unwrap();
        // gate は1個だけ、しかも本物の </head>（<link> の後）直前に入る。
        assert_eq!(out.matches("md:style-gate").count(), 1, "{out}");
        assert!(out.contains("<link><script>/*md:style-gate*/void 0</script></head>"), "{out}");
        // script の中身は壊されない（元の script がそのまま残る）。
        assert!(out.contains(r#"<script>var s="</head>";</script>"#), "{out}");
    }

    #[test]
    fn style_gate_handles_non_utf8() {
        // 非 UTF-8 バイト（0xFF）が混じってもパニックせず、本物の </head> 直前へ入る。
        let mut src = b"<head>".to_vec();
        src.push(0xFF);
        src.extend_from_slice(b"</head><body>x</body>");
        let out = inject_style_gate(src);
        assert!(find_ci_ascii(&out, b"md:style-gate").is_some());
    }

    /// 刻まれた行番号を (タグ名, 行) の並びで拾う。順序が本文どおりであることも見る。
    fn stamps(out: &[u8]) -> Vec<(String, usize)> {
        let s = String::from_utf8_lossy(out).into_owned();
        let mut found = Vec::new();
        let mut rest = s.as_str();
        while let Some(pos) = rest.find(" data-src-line=\"") {
            let head = &rest[..pos];
            let tag = head.rsplit('<').next().unwrap_or("").to_string();
            let after = &rest[pos + " data-src-line=\"".len()..];
            let end = after.find('"').unwrap();
            found.push((tag, after[..end].parse().unwrap()));
            rest = &after[end..];
        }
        found
    }

    #[test]
    fn src_lines_stamp_block_tags_only() {
        let src = b"<html>\n<body>\n<p>a</p>\n<div><span>s</span><li>b</li></div>\n<h2>t</h2>\n</body>\n</html>".to_vec();
        let out = inject_src_lines(src);
        // div / span / html / body は対象外。ブロック要素だけが、本文の行番号で刻まれる。
        assert_eq!(stamps(&out), vec![
            ("p".to_string(), 3),
            ("li".to_string(), 4),
            ("h2".to_string(), 5),
        ]);
    }

    #[test]
    fn src_lines_stamp_table_rows_and_cells() {
        // 表は tr / td / th が錨になる（table 自体は掴む単位として大きすぎる）。
        let out = inject_src_lines(b"<table>\n<tr><th>h</th></tr>\n<tr><td>d</td></tr>\n</table>".to_vec());
        assert_eq!(stamps(&out), vec![
            ("tr".to_string(), 2),
            ("th".to_string(), 2),
            ("tr".to_string(), 3),
            ("td".to_string(), 3),
        ]);
    }

    #[test]
    fn src_lines_insert_before_existing_attributes() {
        let out = inject_src_lines(br#"<p class="a" id="b">x</p>"#.to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s, r#"<p data-src-line="1" class="a" id="b">x</p>"#);
    }

    #[test]
    fn src_lines_match_whole_tag_name() {
        // `<pre>` を見て `<p` と早合点しない。カスタム要素も別物として扱う。
        let out = inject_src_lines(b"<pre>c</pre>\n<p-custom>x</p-custom>\n<paragraph>y</paragraph>".to_vec());
        assert_eq!(stamps(&out), vec![("pre".to_string(), 1)]);
    }

    #[test]
    fn src_lines_ignore_closing_tags() {
        let out = inject_src_lines(b"<p>a</p><p>b</p>".to_vec());
        // 開きタグ 2 つだけ。`</p>` には刻まない。
        assert_eq!(stamps(&out), vec![("p".to_string(), 1), ("p".to_string(), 1)]);
    }

    #[test]
    fn src_lines_uppercase_tags() {
        let out = inject_src_lines(b"<P CLASS=x>y</P>".to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s, r#"<P data-src-line="1" CLASS=x>y</P>"#);
    }

    #[test]
    fn src_lines_skip_raw_text_and_comments() {
        // script / style / textarea / title の中身と HTML コメントに現れる `<p>` は
        // タグではない。刻むと本文に属性文字列が見えてしまう。
        let src = br#"<script>var s = "<p>x</p>";</script>
<style>/* <li>y</li> */</style>
<textarea><p>z</p></textarea>
<title><p>t</p></title>
<!-- <p>c</p> -->
<p>real</p>"#
            .to_vec();
        let out = inject_src_lines(src);
        assert_eq!(stamps(&out), vec![("p".to_string(), 6)]);
        // 素通しした中身は 1 バイトも変わっていない。
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains(r#"<script>var s = "<p>x</p>";</script>"#), "{s}");
        assert!(s.contains("<textarea><p>z</p></textarea>"), "{s}");
    }

    #[test]
    fn src_lines_count_lines_inside_skipped_regions() {
        // 素通しした区間の改行も数えないと、以降の行番号が全部ずれる。
        let out = inject_src_lines(b"<script>\n\n</script>\n<!--\n-->\n<p>x</p>".to_vec());
        assert_eq!(stamps(&out), vec![("p".to_string(), 6)]);
    }

    #[test]
    fn src_lines_unclosed_raw_text_swallows_rest() {
        // 閉じ忘れた script は末尾まで素通し（安全側）。後続に刻まない。
        let out = inject_src_lines(b"<script>\n<p>x</p>".to_vec());
        assert!(stamps(&out).is_empty());
    }

    #[test]
    fn src_lines_noop_when_blocks_exceed_the_limit() {
        // 上限を 1 つでも超えたら 1 つも刻まない（前半だけ刻まない）。
        let src = b"<p>x</p>\n".repeat(STAMP_MAX_UNITS + 1);
        assert_eq!(inject_src_lines(src.clone()), src);
    }

    #[test]
    fn src_lines_stamp_up_to_the_limit() {
        let src = b"<p>x</p>\n".repeat(STAMP_MAX_UNITS);
        assert_eq!(stamps(&inject_src_lines(src)).len(), STAMP_MAX_UNITS);
    }

    #[test]
    fn src_lines_ignore_the_size_of_embedded_data() {
        // 1MB を超えるデータを script に埋め込んでいても、刻む要素が少なければ刻む。
        let mut src = b"<h1>t</h1>\n<script type=\"application/json\">".to_vec();
        src.extend(std::iter::repeat(b'1').take(2_000_000));
        src.extend_from_slice(b"</script>\n<p>x</p>");
        assert_eq!(stamps(&inject_src_lines(src)), vec![
            ("h1".to_string(), 1),
            ("p".to_string(), 3),
        ]);
    }

    #[test]
    fn src_lines_handle_non_utf8() {
        // 非 UTF-8 バイトが混じってもパニックせず、行は刻まれる。
        let mut src = b"<p>".to_vec();
        src.push(0xFF);
        src.extend_from_slice(b"</p>");
        let out = inject_src_lines(src);
        assert_eq!(find_ci_ascii(&out, br#"<p data-src-line="1">"#), Some(0));
        assert!(out.contains(&0xFF));
    }

    #[test]
    fn src_lines_do_not_read_inside_attribute_values() {
        // 属性値の中の `<li>` をタグと見なすと、差し込む `"` が引用値を閉じてタグごと壊れる。
        // Bootstrap の data-bs-content / Alpine・Vue のインラインテンプレートで実在する書き方。
        let out = inject_src_lines(br#"<td data-tpl="<li>x</li>">v</td>"#.to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s, r#"<td data-src-line="1" data-tpl="<li>x</li>">v</td>"#);

        // 刻まない側のタグでも同じ（`<a>` の属性値が本文へ漏れない）。
        let out = inject_src_lines(br#"<a title="<p>">v</a>"#.to_vec());
        assert_eq!(String::from_utf8(out).unwrap(), r#"<a title="<p>">v</a>"#);

        // 単引用でも、引用の中の `>` でタグを閉じないことでも同じ。
        let out = inject_src_lines(br#"<p title='a>b'>x</p>"#.to_vec());
        assert_eq!(String::from_utf8(out).unwrap(), r#"<p data-src-line="1" title='a>b'>x</p>"#);
    }

    #[test]
    fn src_lines_keep_anchors_after_attribute_values_that_look_opaque() {
        // 属性値の中の `<script>` を本物と誤認すると、そこから本物の `</script>` までが
        // 素通しになって、間のブロック要素が刻まれないまま落ちる。
        let src = b"<div data-x=\"<script>\"></div>\n<p>one</p>\n<script>s</script>\n<p>two</p>".to_vec();
        assert_eq!(stamps(&inject_src_lines(src)), vec![
            ("p".to_string(), 2),
            ("p".to_string(), 4),
        ]);

        // `<!--` も同じ。閉じが無いので、誤認すると以降が丸ごと落ちる。
        let src = b"<a title=\"<!--\">x</a>\n<p>one</p>".to_vec();
        assert_eq!(stamps(&inject_src_lines(src)), vec![("p".to_string(), 2)]);
    }

    #[test]
    fn src_lines_accept_close_tags_with_trailing_space() {
        // ブラウザは終了タグ名の後の空白を許す。`</script>` という並びだけを探すと
        // 次の本物まで素通しになり、間の行が刻まれない。
        let src = b"<script>1</script >\n<p>a</p>\n<script>2</script>\n<p>b</p>".to_vec();
        assert_eq!(stamps(&inject_src_lines(src)), vec![
            ("p".to_string(), 2),
            ("p".to_string(), 4),
        ]);
    }

    #[test]
    fn src_lines_skip_text_that_shows_through() {
        // 中身がそのまま画面に出る要素は素通しする（textarea と同じ理由）。
        let out = inject_src_lines(b"<xmp><p>a</p></xmp>\n<p>b</p>".to_vec());
        assert_eq!(stamps(&out), vec![("p".to_string(), 2)]);
        // plaintext は閉じタグを持たない。以降すべてがプレーンテキストになる。
        let out = inject_src_lines(b"<plaintext><p>a</p>\n<p>b</p>".to_vec());
        assert!(stamps(&out).is_empty());
    }

    #[test]
    fn src_lines_win_over_an_existing_attribute() {
        // md-preview 自身の --html ダンプを .html として開くとこの入力になる。
        // 重複属性は先勝ちなので、こちらが差した値が採用される。
        let out = inject_src_lines(br#"<p data-src-line="42">a</p>"#.to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s, r#"<p data-src-line="1" data-src-line="42">a</p>"#);
    }

    #[test]
    fn src_lines_and_style_gate_compose_either_way() {
        // 本番経路は 2 つを順に通す。差し込む文字列が互いのパターンを含まず、改行も
        // 足さないので順序に依存しない——依存し始めたらここが落ちる。
        let src = b"<html>\n<head><link></head>\n<body>\n<p>x</p>\n</body>".to_vec();
        let a = inject_style_gate(inject_src_lines(src.clone()));
        let b = inject_src_lines(inject_style_gate(src));
        assert_eq!(a, b);
        let s = String::from_utf8(a).unwrap();
        assert!(s.contains(r#"<p data-src-line="4">"#), "{s}");
        assert_eq!(s.matches("md:style-gate").count(), 1, "{s}");
    }

    #[test]
    fn src_lines_count_crlf_as_one_line() {
        let out = inject_src_lines(b"<p>a</p>\r\n<p>b</p>\r\n<p>c</p>".to_vec());
        assert_eq!(stamps(&out), vec![
            ("p".to_string(), 1),
            ("p".to_string(), 2),
            ("p".to_string(), 3),
        ]);
    }

    #[test]
    fn src_lines_keep_scanning_after_an_unquoted_apostrophe() {
        // 引用が始まるのは属性値の先頭だけ。タグの中のどの `'` でも引用扱いにすると、
        // 引用符無しの属性値に含まれるアポストロフィで次の `'` か EOF まで飲み込む。
        let out = inject_src_lines(b"<p title=Bob's>a</p>\n<p>b</p>\n<p>c</p>".to_vec());
        assert_eq!(stamps(&out), vec![
            ("p".to_string(), 1),
            ("p".to_string(), 2),
            ("p".to_string(), 3),
        ]);
    }

    #[test]
    fn src_lines_degrade_without_breaking_the_page() {
        // 走査が誤っても配信物を壊さないこと。差し込みは常にタグ名の直後なので、
        // 飲み込んだ区間はそのまま出る＝錨が減るだけで済む。この性質が崩れると、
        // 走査の穴が「刻み漏れ」ではなく「他人のページの破壊」になる。
        let src = br#"<p data-x="<b>" title='a>b' onclick="if(x<y){}">t</p>"#.to_vec();
        let out = inject_src_lines(src.clone());
        let s = String::from_utf8(out).unwrap();
        // 刻んだ属性を抜くと元のバイト列に戻る。
        assert_eq!(s.replace(r#" data-src-line="1""#, ""), String::from_utf8(src).unwrap());
    }

    #[test]
    fn style_gate_accepts_close_tags_with_trailing_space() {
        // gate 側の走査も `</script >` を終端と認める（行の錨と同じ規則で読む）。
        let src = b"<head><script>var s=\"</head>\";</script ><link></head><body>x</body>".to_vec();
        let out = String::from_utf8(inject_style_gate(src)).unwrap();
        assert_eq!(out.matches("md:style-gate").count(), 1, "{out}");
        assert!(out.contains("<link><script>/*md:style-gate*/void 0</script></head>"), "{out}");
    }

    #[test]
    fn style_gate_skips_pseudo_head_inside_title() {
        // `<title>` の中身はタグとして読まない。ここへ gate を入れるとタイトルが壊れる。
        let src = b"<head><title></head></title><link></head><body>x</body>".to_vec();
        let out = String::from_utf8(inject_style_gate(src)).unwrap();
        assert_eq!(out.matches("md:style-gate").count(), 1, "{out}");
        assert!(out.contains("<title></head></title>"), "{out}");
        assert!(out.contains("<link><script>/*md:style-gate*/void 0</script></head>"), "{out}");
    }

    #[test]
    fn src_lines_number_blocks_sharing_a_line() {
        // 1 行に並んだ要素は 2 つ目から「その行で何番目か」を持つ。行が変われば数え直す。
        let out = inject_src_lines(b"<h2>A</h2><p>a</p><h3>B</h3>\n<p>b</p><p>c</p>".to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(
            s,
            concat!(
                r#"<h2 data-src-line="1">A</h2><p data-src-line="1" data-src-nth="2">a</p>"#,
                r#"<h3 data-src-line="1" data-src-nth="3">B</h3>"#,
                "\n",
                r#"<p data-src-line="2">b</p><p data-src-line="2" data-src-nth="2">c</p>"#,
            )
        );
    }

    #[test]
    fn src_lines_add_no_nth_when_each_line_has_one_block() {
        let out = inject_src_lines(b"<h1>t</h1>\n<p>a</p>\n<p>b</p>".to_vec());
        let s = String::from_utf8(out).unwrap();
        assert!(!s.contains("data-src-nth"), "{s}");
    }

    #[test]
    fn src_lines_number_nested_blocks_in_document_order() {
        // 入れ子も開きタグの順に数える（blockquote の中の p は blockquote の次）。
        let out = inject_src_lines(b"<blockquote><p>x</p><p>y</p></blockquote>".to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(
            s,
            concat!(
                r#"<blockquote data-src-line="1"><p data-src-line="1" data-src-nth="2">x</p>"#,
                r#"<p data-src-line="1" data-src-nth="3">y</p></blockquote>"#,
            )
        );
    }

    #[test]
    fn src_lines_count_an_element_by_the_line_its_tag_starts_on() {
        // 開きタグが行をまたいでも、数えるのはタグが始まった行。直後の行の要素は 1 番目に戻る。
        let out = inject_src_lines(b"<p>a</p><p\nclass=x>b</p><p>c</p>".to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(
            s,
            concat!(
                r#"<p data-src-line="1">a</p><p data-src-line="1" data-src-nth="2""#,
                "\n",
                r#"class=x>b</p><p data-src-line="2">c</p>"#,
            )
        );
    }

    #[test]
    fn src_lines_leave_bare_angle_brackets_alone() {
        // `a < b` の `<` はタグではない。読み飛ばすと後続のブロックまで落ちる。
        let out = inject_src_lines(b"a < b 5<6\n<p>x</p>".to_vec());
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s, "a < b 5<6\n<p data-src-line=\"2\">x</p>");
    }

    #[test]
    fn find_ci_ascii_edges() {
        assert_eq!(find_ci_ascii(b"", b"x"), None);          // hay 空
        assert_eq!(find_ci_ascii(b"ab", b"abc"), None);      // needle > hay（アンダーフロー防止）
        assert_eq!(find_ci_ascii(b"abc", b""), None);        // needle 空
        assert_eq!(find_ci_ascii(b"aXaX", b"ax"), Some(0));  // 最初の一致・大小無視
    }

    #[test]
    fn md_fragment_embeds_file_link_relative_to_the_md_file() {
        // ?file= の配信経路でも、単独行ファイルリンクが
        // 「その md ファイルがある場所」基準で展開されること。
        let dir = std::env::temp_dir().join("md-req-embed-test/sub");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("code.txt"), "one\ntwo\nthree\n").unwrap();
        let md = dir.join("doc.md");
        std::fs::write(&md, "[code](./code.txt#L2)\n").unwrap();

        let r = render_file(&md, &dir, ViewMode::Normal, Policy::default()).unwrap();
        assert_eq!(r.kind, ViewKind::Markdown);
        assert!(r.html.contains("code-embed"), "not embedded: {}", r.html);
        assert!(r.html.contains(">two</code>"), "wrong line: {}", r.html);
    }

    #[test]
    fn file_list_is_recursive_shallow_first_and_skips_heavy_dirs() {
        let root = std::env::temp_dir().join("md-filelist-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects")).unwrap();
        std::fs::create_dir_all(root.join(".github")).unwrap();
        std::fs::write(root.join("b.md"), "x").unwrap();
        std::fs::write(root.join("a.md"), "x").unwrap();
        std::fs::write(root.join("sub/c.txt"), "x").unwrap();
        std::fs::write(root.join("sub/deep/d.md"), "x").unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "x").unwrap();
        std::fs::write(root.join(".git/objects/blob"), "x").unwrap();
        std::fs::write(root.join(".github/ci.yml"), "x").unwrap();

        let mut out = Vec::new();
        assert_eq!(collect_files(&root, &mut out), None);

        // 一覧が返すのは識別子（絶対パス）。root を剥いで中身を見る。
        let ids: Vec<String> = out.iter().map(|p| display_id(&root, p)).collect();
        // 幅優先なので浅い階層が必ず先。各階層は名前順。
        assert_eq!(ids[0], "a.md");
        assert_eq!(ids[1], "b.md");
        // 深さ 1 のファイルは、深さ 2 のファイルより必ず前に来る。
        let i_shallow = ids.iter().position(|p| p == "sub/c.txt").unwrap();
        let i_deep = ids.iter().position(|p| p == "sub/deep/d.md").unwrap();
        assert!(i_shallow < i_deep, "{ids:?}");
        // 依存物・VCS 内部は除外、設定系の隠しディレクトリは残す。
        assert!(!ids.iter().any(|p| p.starts_with("node_modules/")), "{ids:?}");
        assert!(!ids.iter().any(|p| p.starts_with(".git/")), "{ids:?}");
        assert!(ids.contains(&".github/ci.yml".to_string()), "{ids:?}");
        // 入れ子も拾う。
        assert!(ids.contains(&"sub/c.txt".to_string()), "{ids:?}");
        assert!(ids.contains(&"sub/deep/d.md".to_string()), "{ids:?}");

        // レスポンスは {"files":[...],"truncated":false}。
        let resp = handle_files(&root);
        assert_eq!(resp.status(), 200);
        let body = String::from_utf8_lossy(resp.body()).into_owned();
        assert!(body.starts_with(r#"{"files":["#), "{body}");
        assert!(body.contains(r#""truncated":false"#), "{body}");
        assert!(body.contains(&json_string(&root.join("sub/deep/d.md").to_string_lossy())), "{body}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn file_list_stops_reading_a_huge_directory_at_the_cap() {
        let root = std::env::temp_dir().join("md-filelist-cap-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for i in 0..30 {
            std::fs::write(root.join(format!("f{i:02}.md")), "x").unwrap();
        }
        std::fs::write(root.join("sub/deep.md"), "x").unwrap();

        let mut out = Vec::new();
        assert_eq!(collect_files_capped(&root, &mut out, 10, 100), Some(Truncation::Files));
        assert_eq!(out.len(), 10, "{out:?}");
        // 読んだ分は名前順に並ぶ。
        let mut sorted = out.clone();
        sorted.sort();
        assert_eq!(out, sorted);
        assert!(!out.iter().any(|p| p.ends_with("deep.md")), "{out:?}");

        // 上限ちょうどなら打ち切りではない。
        let mut out = Vec::new();
        assert_eq!(collect_files_capped(&root, &mut out, 31, 100), None);
        assert_eq!(out.len(), 31);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn file_list_drops_subdirectories_beyond_the_directory_cap_but_keeps_files() {
        let root = std::env::temp_dir().join("md-filelist-dircap-test");
        let _ = std::fs::remove_dir_all(&root);
        for i in 0..20 {
            std::fs::create_dir_all(root.join(format!("d{i:02}"))).unwrap();
            std::fs::write(root.join(format!("d{i:02}/x.md")), "x").unwrap();
        }
        std::fs::write(root.join("top.md"), "x").unwrap();

        let mut out = Vec::new();
        // root 自身と、あと 4 つのディレクトリまで。
        assert_eq!(collect_files_capped(&root, &mut out, 1000, 5), Some(Truncation::Dirs));
        assert!(out.contains(&file_id(&root.join("top.md"))), "{out:?}");
        let nested = out.iter().filter(|p| p.ends_with("/x.md")).count();
        assert_eq!(nested, 4, "{out:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tree_listing_reads_up_to_the_cap_and_marks_the_rest() {
        let root = std::env::temp_dir().join("md-dirlist-cap-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..12 {
            std::fs::write(root.join(format!("f{i:02}.md")), "x").unwrap();
        }

        let body = String::from_utf8(list_dir_json_capped(&root, 5)).unwrap();
        assert_eq!(body.matches(r#""kind":"file""#).count(), 5, "{body}");
        assert!(body.ends_with(r#"{"kind":"more","limit":5}]"#), "{body}");

        // 上限に届かなければ印は付かず、全部が名前順に並ぶ。
        let body = String::from_utf8(list_dir_json_capped(&root, 12)).unwrap();
        assert_eq!(body.matches(r#""kind":"file""#).count(), 12, "{body}");
        assert!(!body.contains(r#""more""#), "{body}");
        let f00 = body.find("f00.md").unwrap();
        let f11 = body.find("f11.md").unwrap();
        assert!(f00 < f11, "{body}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn file_list_reports_depth_truncation_with_matching_limit() {
        // 深さ上限より深い枝を刈ったら、黙って落とさず Depth として報告すること。
        // 警告文の数値は JSON の limit を使うので、理由と上限が対応していることも見る。
        let root = std::env::temp_dir().join("md-filelist-depth-test");
        let _ = std::fs::remove_dir_all(&root);
        let mut deep = root.clone();
        for i in 0..(FILE_LIST_MAX_DEPTH + 2) {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("buried.md"), "x").unwrap();
        std::fs::write(root.join("top.md"), "x").unwrap();

        let mut out = Vec::new();
        assert_eq!(collect_files(&root, &mut out), Some(Truncation::Depth));
        assert!(out.contains(&file_id(&root.join("top.md"))), "{out:?}");
        assert!(!out.iter().any(|p| p.ends_with("buried.md")), "{out:?}");

        let body = String::from_utf8_lossy(handle_files(&root).body()).into_owned();
        assert!(body.contains(r#""truncated":true"#), "{body}");
        assert!(body.contains(r#""reason":"depth""#), "{body}");
        assert!(body.contains(&format!(r#""limit":{}"#, FILE_LIST_MAX_DEPTH)), "{body}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_finds_markdown_directly_below_and_nested() {
        let root = std::env::temp_dir().join("md-hasmd-yes-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("nested/sub/deep")).unwrap();
        std::fs::write(root.join("a.md"), "x").unwrap();
        // 拡張子は .markdown も Markdown 扱い（classify_ext と揃っていること）。
        std::fs::write(root.join("nested/sub/deep/d.markdown"), "x").unwrap();

        assert_eq!(md_presence(&root), MdPresence::Yes);
        assert_eq!(md_presence(&root.join("nested")), MdPresence::Yes);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_answers_no_for_a_tree_without_markdown() {
        // root は正規化済みであることが前提（`resolve_tree_dir` が識別子と突き合わせる）。
        let root = std::env::temp_dir().canonicalize().unwrap().join("md-hasmd-no-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::write(root.join("note.txt"), "x").unwrap();
        std::fs::write(root.join("sub/deep/main.rs"), "x").unwrap();

        assert_eq!(md_presence(&root), MdPresence::No);

        let resp = handle_has_md(&file_id(&root), &root);
        assert_eq!(resp.status(), 200);
        let body = String::from_utf8_lossy(resp.body()).into_owned();
        assert!(body.contains(r#"{"has_md":"no"}"#), "{body}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_answers_unknown_when_the_depth_budget_cuts_the_branch() {
        let root = std::env::temp_dir().canonicalize().unwrap().join("md-hasmd-depth-test");
        let _ = std::fs::remove_dir_all(&root);
        let mut deep = root.clone();
        for _ in 0..(HAS_MD_MAX_DEPTH + 2) {
            deep = deep.join("d");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("buried.md"), "x").unwrap();

        assert_eq!(md_presence(&root), MdPresence::Unknown);

        let resp = handle_has_md(&file_id(&root), &root);
        let body = String::from_utf8_lossy(resp.body()).into_owned();
        assert!(body.contains(r#"{"has_md":"unknown"}"#), "{body}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_still_reaches_the_deepest_allowed_level() {
        // 境界の内側。予算を締めすぎる回帰（`depth + 1 > MAX` を `depth >= MAX` に
        // するなど）は、超えた側のテストだけでは捕まらない。
        let root = std::env::temp_dir().join("md-hasmd-depth-edge-test");
        let _ = std::fs::remove_dir_all(&root);
        let mut deep = root.clone();
        for _ in 0..HAS_MD_MAX_DEPTH {
            deep = deep.join("d");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("edge.md"), "x").unwrap();

        assert_eq!(md_presence(&root), MdPresence::Yes);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_finishes_within_the_directory_budget() {
        // 境界の内側。予算ちょうどまでは Unknown にせず No と言い切ること。
        // 起点自身も 1 つと数えるので、サブディレクトリは上限より 1 つ少なくする。
        let root = std::env::temp_dir().join("md-hasmd-dirs-edge-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..(HAS_MD_MAX_DIRS - 1) {
            std::fs::create_dir(root.join(format!("d{i:05}"))).unwrap();
        }

        assert_eq!(md_presence(&root), MdPresence::No);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_prefers_a_found_answer_over_a_cut_branch() {
        // 刈られた枝があっても、他の枝で見つかれば Yes。不明が答えを覆い隠さないこと。
        let root = std::env::temp_dir().join("md-hasmd-mixed-test");
        let _ = std::fs::remove_dir_all(&root);
        let mut deep = root.clone();
        for _ in 0..(HAS_MD_MAX_DEPTH + 2) {
            deep = deep.join("d");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("buried.md"), "x").unwrap();
        std::fs::write(root.join("top.md"), "x").unwrap();

        assert_eq!(md_presence(&root), MdPresence::Yes);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_answers_unknown_when_the_directory_budget_runs_out() {
        // 予算が実際に走査を止めること。深さ 1 に平らに並べるので、深さ予算は発火しない。
        let root = std::env::temp_dir().join("md-hasmd-dirs-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..(HAS_MD_MAX_DIRS + 1) {
            std::fs::create_dir(root.join(format!("d{i:05}"))).unwrap();
        }

        assert_eq!(md_presence(&root), MdPresence::Unknown);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_ignores_markdown_inside_denylisted_dirs() {
        // 除外リストの中の md は数えない（⌘P の一覧と見え方を揃える）。
        // ただし聞かれた起点そのものは除外しない。
        let root = std::env::temp_dir().join("md-hasmd-deny-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("node_modules/pkg/readme.md"), "x").unwrap();

        assert_eq!(md_presence(&root), MdPresence::No);
        assert_eq!(md_presence(&root.join("node_modules")), MdPresence::Yes);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn has_md_does_not_follow_directory_symlinks() {
        // No が返ること。リンクを辿っていたら自己ループが深さ予算に当たって
        // Unknown になるので、この値が「辿っていない」を区別している。
        let root = std::env::temp_dir().join("md-hasmd-link-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("loop")).unwrap();
        std::os::unix::fs::symlink(root.join("loop"), root.join("loop/self")).unwrap();

        assert_eq!(md_presence(&root), MdPresence::No);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn has_md_rejects_paths_outside_the_root() {
        // root が正規化済みであることを前提にする（実アプリの root は resolve_arg_path が
        // canonicalize している）。macOS の temp_dir は /var/folders/... で
        // /private/var/... へのリンクなので、ここで揃える。
        let root = std::env::temp_dir().canonicalize().unwrap().join("md-hasmd-guard-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.parent().unwrap().join("md-hasmd-guard-outside")).unwrap();
        std::fs::write(root.join("a.md"), "x").unwrap();

        let id = |rel: &str| file_id(&root.join(rel));
        // root の外のディレクトリは、実在していてもツリーには出さない。
        let outside = file_id(&root.parent().unwrap().join("md-hasmd-guard-outside"));
        assert_eq!(handle_has_md(&outside, &root).status(), 404);
        // 識別子でないもの（root 相対）は関門を通らない。
        assert_eq!(handle_has_md("sub", &root).status(), 404);
        // ディレクトリでないものを聞かれても 404（?dir= と同じゲート）。
        assert_eq!(handle_has_md(&id("a.md"), &root).status(), 404);
        assert_eq!(handle_has_md(&file_id(&root), &root).status(), 200);
        assert_eq!(handle_has_md(&id("sub"), &root).status(), 200);

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(root.parent().unwrap().join("md-hasmd-guard-outside"));
    }

    #[test]
    fn file_list_does_not_report_denylisted_dirs_as_truncation() {
        // 除外リストは意図した除外なので、警告（打ち切り）扱いにしないこと。
        let root = std::env::temp_dir().join("md-filelist-deny-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "x").unwrap();
        std::fs::write(root.join("a.md"), "x").unwrap();

        let mut out = Vec::new();
        assert_eq!(collect_files(&root, &mut out), None);
        assert_eq!(out, vec![file_id(&root.join("a.md"))]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn routes_are_keyed_not_prefix_matched() {
        // 似た名前のキーが互いを食わないこと（以前は strip_prefix の順序で守っていた）。
        assert_eq!(parse_route("/", "files=1"), Route::Files);
        assert_eq!(parse_route("/", "changed=1"), Route::Changed);
        assert_eq!(parse_route("/", "file=a.md"), Route::View("a.md".to_string()));
        assert_eq!(parse_route("/", "diffstat=a.md"), Route::DiffStat("a.md".to_string()));
        assert_eq!(parse_route("/", "has_md=sub"), Route::HasMd("sub".to_string()));
        // 値は percent-decode される。
        assert_eq!(
            parse_route("/", "file=sub%20dir%2Fa.md"),
            Route::View("sub dir/a.md".to_string())
        );
    }

    #[test]
    fn every_target_route_takes_an_identifier() {
        // 対象の指し方は識別子 1 通りだけ（番兵クエリ `?raw=1` はもう無い）。
        // parse_route は形を見ない。絶対パスかどうかを見るのは id_to_path。
        assert_eq!(parse_route("/", "raw=a.md"), Route::Raw("a.md".to_string()));
        assert_eq!(parse_route("/", "diff=/out/a.md"), Route::Diff("/out/a.md".to_string()));
        // かつて番兵だった "1" は、いまはそういう名前のファイル指定（無ければ 404）。
        assert_eq!(parse_route("/", "raw=1"), Route::Raw("1".to_string()));
        // `?body=1` は消えたので、知らないキーとしてアセット配信に落ちる。
        assert_eq!(parse_route("/x.png", "body=1"), Route::Asset("/x.png"));
    }

    #[test]
    fn non_query_routes() {
        assert_eq!(parse_route("/__lib/mermaid.min.js", ""), Route::BuiltinLib("mermaid.min.js"));
        assert_eq!(parse_route("/", ""), Route::Index);
        // 知らないクエリの付いた `/` は初期ページにしない（ヘッダの無い画面を別の URL で開かせない）。
        assert_eq!(parse_route("/", "foo"), Route::NotFound);
        assert_eq!(parse_route("/", "foo=bar"), Route::NotFound);
        assert_eq!(parse_route("/img/a.png", ""), Route::Asset("/img/a.png"));
        // 知らないキーはアセット配信に落ちる（クエリ付きの画像 URL 等）。
        assert_eq!(parse_route("/img/a.png", "v=2"), Route::Asset("/img/a.png"));
    }

    #[test]
    fn fragments_always_carry_the_markdown_body_wrapper() {
        // プレビュー枠は丸ごと差し替わるので、ラッパはフラグメント側が必ず付ける。
        let body = String::from_utf8_lossy(respond_fragment("", "x".into()).body()).into_owned();
        assert_eq!(body, r#"<div class="markdown-body">x</div>"#);
        let src = String::from_utf8_lossy(respond_fragment("source-page", "x".into()).body()).into_owned();
        assert_eq!(src, r#"<div class="markdown-body source-page">x</div>"#);
    }

    #[test]
    fn changed_json_is_empty_array_outside_repo() {
        let root = std::env::temp_dir().join(format!("md-changed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), "x").unwrap();

        let resp = handle_changed(&root);
        assert_eq!(resp.status(), 200);
        assert_eq!(String::from_utf8_lossy(resp.body()), r#"{"changed":[]}"#);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn html_is_rendered_as_iframe_without_reading_the_file() {
        // html は中身を読まずに iframe を返す（描くのは WebView 側）。存在しない
        // パスでも 200 になるのはそのため。
        let root = Path::new("/tmp/whatever");
        let r = render_file(Path::new("/tmp/whatever/foo.html"), root, ViewMode::Normal, Policy::default()).unwrap();
        assert_eq!(r.kind, ViewKind::HtmlPage);
        assert_eq!(r.body_class, "html-page");
        assert!(r.html.contains(r#"class="html-frame""#), "{}", r.html);
        assert!(r.html.contains(r#"src="/foo.html""#), "{}", r.html);
        // raw トグル時はソース扱いなので、読めなければ None（404）。
        assert!(render_file(Path::new("/tmp/whatever/foo.html"), root, ViewMode::RawSource, Policy::default()).is_none());
    }

    // ── CSP のヘッダ ──────────────────────────────────────────────

    /// 抜けるときに消す一時ディレクトリ。
    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmp(tag: &str) -> Tmp {
        let d = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("md-req-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Tmp(d)
    }

    fn ctx_with(root: &Path, policy: Policy) -> RequestContext {
        RequestContext::new(
            root.to_path_buf(),
            b"<!-- index -->".to_vec(),
            &crate::app_config::PageInputs { policy, ..Default::default() },
        )
    }

    fn csp_of(resp: &Response) -> Option<String> {
        resp.headers().get("Content-Security-Policy").map(|v| v.to_str().unwrap().to_string())
    }

    fn script_src(resp: &Response) -> String {
        let csp = csp_of(resp).expect("CSP のヘッダが無い");
        csp.split("; ").find(|d| d.starts_with("script-src")).unwrap().to_string()
    }

    const TRUSTED: Policy = Policy { trusted: true };

    #[test]
    fn only_the_bare_index_goes_without_a_header() {
        let d = tmp("idx");
        for policy in [Policy::default(), TRUSTED] {
            let ctx = ctx_with(&d.0, policy);
            let index = handle_request(&ctx, "/", "", &HeaderMap::new());
            assert_eq!(index.status(), 200);
            assert_eq!(csp_of(&index), None, "md の画面は meta だけで守る");
            assert!(index.headers().get("X-Content-Type-Options").is_none());

            let unknown = handle_request(&ctx, "/", "foo", &HeaderMap::new());
            assert_eq!(unknown.status(), 404, "知らないクエリの付いた / は 404");
            assert_eq!(script_src(&unknown), "script-src 'none'");
        }
    }

    #[test]
    fn query_routes_are_other_even_when_document_scripts_are_on() {
        let d = tmp("query");
        std::fs::write(d.0.join("a.md"), "# a").unwrap();
        std::fs::write(d.0.join("p.html"), "<p>x</p>").unwrap();
        let ctx = ctx_with(&d.0, TRUSTED);
        let root = d.0.to_string_lossy().into_owned();
        let md = d.0.join("a.md").to_string_lossy().into_owned();
        let html = d.0.join("p.html").to_string_lossy().into_owned();
        for q in [
            format!("dir={root}"),
            format!("has_md={root}"),
            "files=1".to_string(),
            "changed=1".to_string(),
            format!("file={md}"),
            format!("file={html}"),
            format!("raw={md}"),
            format!("diff={md}"),
            format!("diffstat={md}"),
            "file=/nope.md".to_string(),
        ] {
            // `/x.png?file=` もクエリのキーで先に振り分けられるので、パスに関係なく同じ。
            for path in ["/", "/p.html"] {
                let resp = handle_request(&ctx, path, &q, &HeaderMap::new());
                assert_eq!(script_src(&resp), "script-src 'none'", "{path}?{q}");
                assert_eq!(resp.headers().get("X-Content-Type-Options").unwrap(), "nosniff", "{path}?{q}");
            }
        }
    }

    #[test]
    fn documents_loosen_script_src_only_when_the_setting_is_on() {
        let d = tmp("doc");
        std::fs::write(d.0.join("a.md"), "# a").unwrap();
        std::fs::write(d.0.join("p.html"), "<html><head><title>t</title></head><body></body></html>").unwrap();
        std::fs::write(d.0.join("p.htm"), "<p>x</p>").unwrap();
        std::fs::write(d.0.join("i.png"), [0x89, b'P', b'N', b'G']).unwrap();
        std::fs::write(d.0.join("s.svg"), "<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();

        let off = ctx_with(&d.0, Policy::default());
        let on = ctx_with(&d.0, TRUSTED);
        let open = "script-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob: https: http:";
        for path in ["/a.md", "/p.html", "/p.htm"] {
            assert_eq!(script_src(&handle_request(&off, path, "", &HeaderMap::new())), "script-src 'none'", "{path}");
            assert_eq!(script_src(&handle_request(&on, path, "", &HeaderMap::new())), open, "{path}");
        }
        for path in ["/i.png", "/s.svg", "/__lib/mermaid.min.js", "/__lib/nope.js", "/missing.png", "/missing.html"] {
            for ctx in [&off, &on] {
                let resp = handle_request(ctx, path, "", &HeaderMap::new());
                assert_eq!(script_src(&resp), "script-src 'none'", "{path}");
                assert_eq!(resp.headers().get("X-Content-Type-Options").unwrap(), "nosniff");
            }
        }
    }

    #[test]
    fn the_style_gate_rides_only_with_document_scripts() {
        let d = tmp("gate");
        std::fs::write(d.0.join("p.html"), "<html><head><title>t</title></head><body></body></html>").unwrap();
        let body = |policy| {
            let resp = handle_request(&ctx_with(&d.0, policy), "/p.html", "", &HeaderMap::new());
            String::from_utf8(resp.body().to_vec()).unwrap()
        };
        assert!(!body(Policy::default()).contains("md:style-gate"));
        assert!(body(TRUSTED).contains("md:style-gate"));
    }

    #[test]
    fn a_url_and_its_target_must_agree_on_the_kind() {
        let d = tmp("mismatch");
        std::fs::write(d.0.join("real.html"), "<p>x</p>").unwrap();
        std::fs::write(d.0.join("real.htm"), "<p>x</p>").unwrap();
        std::fs::write(d.0.join("note.md"), "# n").unwrap();
        std::fs::write(d.0.join("pic.png"), [0x89]).unwrap();
        let link = |name: &str, to: &str| std::os::unix::fs::symlink(d.0.join(to), d.0.join(name)).unwrap();
        link("disguised.png", "real.html");
        link("alias.html", "real.htm");
        link("md-as-html.html", "note.md");
        link("html-as-md.md", "real.html");
        link("pic-as-html.html", "pic.png");
        link("other.png", "pic.png");

        for policy in [Policy::default(), TRUSTED] {
            let ctx = ctx_with(&d.0, policy);
            let get = |p: &str| handle_request(&ctx, p, "", &HeaderMap::new());
            for p in ["/disguised.png", "/md-as-html.html", "/html-as-md.md", "/pic-as-html.html"] {
                let resp = get(p);
                assert_eq!(resp.status(), 404, "{p}");
                assert_eq!(script_src(&resp), "script-src 'none'", "{p}");
            }
            // 同じ種類どうしのリンクは今までどおり読める。
            assert_eq!(get("/alias.html").status(), 200);
            assert_eq!(get("/other.png").status(), 200);
            // root の外を指す `/__abs/` も同じ規則。
            let abs = format!("{}{}", ABS_PREFIX, d.0.join("disguised.png").to_string_lossy().trim_start_matches('/'));
            assert_eq!(get(&abs).status(), 404);
        }
    }

    #[test]
    fn builtin_lib_serves_only_the_two_exact_names() {
        let d = tmp("lib");
        let ctx = ctx_with(&d.0, Policy::default());
        for name in ["mermaid.min.js", "drawio-viewer.min.js"] {
            assert_eq!(handle_request(&ctx, &format!("/__lib/{name}"), "", &HeaderMap::new()).status(), 200);
        }
        for p in [
            "/__lib/",
            "/__lib/none",
            "/__lib/Mermaid.min.js",
            "/__lib/./mermaid.min.js",
            "/__lib/../__lib/mermaid.min.js",
            "/__lib//mermaid.min.js",
            "/__lib/mermaid.min.js/",
            "/__lib/mermaid.min.js%00",
        ] {
            assert_eq!(handle_request(&ctx, p, "", &HeaderMap::new()).status(), 404, "{p}");
        }
    }

    // ── 動画・音声の Range ──────────────────────────────────────────

    fn range(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("Range", HeaderValue::from_str(v).unwrap());
        h
    }

    #[test]
    fn range_headers_are_read_as_one_byte_span() {
        assert_eq!(parse_range("bytes=0-1", 10), Some(ByteRange::Part(0, 1)));
        assert_eq!(parse_range("bytes=4-", 10), Some(ByteRange::Part(4, 9)));
        assert_eq!(parse_range("bytes=-3", 10), Some(ByteRange::Part(7, 9)));
        assert_eq!(parse_range("bytes=-30", 10), Some(ByteRange::Part(0, 9)));
        assert_eq!(parse_range("bytes=5-100", 10), Some(ByteRange::Part(5, 9)));
        assert_eq!(parse_range("bytes=10-", 10), Some(ByteRange::Unsatisfiable));
        assert_eq!(parse_range("bytes=-0", 10), Some(ByteRange::Unsatisfiable));
        assert_eq!(parse_range("bytes=0-", 0), Some(ByteRange::Unsatisfiable));
        // 読めない書き方と複数の範囲は無視して全体を返す。
        for bad in ["bytes=5-2", "bytes=a-b", "items=0-1", "bytes=0-1,4-5", "bytes=-", "0-1"] {
            assert_eq!(parse_range(bad, 10), None, "{bad}");
        }
        // 広い範囲は 1 回ぶんの上限で切る。
        assert_eq!(parse_range("bytes=0-", u64::MAX), Some(ByteRange::Part(0, RANGE_CHUNK_MAX - 1)));
        assert_eq!(parse_range("bytes=100-", 1 << 40), Some(ByteRange::Part(100, 100 + RANGE_CHUNK_MAX - 1)));
    }

    #[test]
    fn media_ranges_come_back_as_partial_content() {
        let d = tmp("range");
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        std::fs::write(d.0.join("v.mp4"), &data).unwrap();
        let ctx = ctx_with(&d.0, Policy::default());

        let resp = handle_request(&ctx, "/v.mp4", "", &range("bytes=10-19"));
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.headers().get("Content-Range").unwrap(), "bytes 10-19/1000");
        assert_eq!(resp.headers().get("Content-Type").unwrap(), "video/mp4");
        assert_eq!(resp.headers().get("Accept-Ranges").unwrap(), "bytes");
        assert_eq!(resp.headers().get("Content-Length").unwrap(), "10");
        assert_eq!(&resp.body()[..], &data[10..20]);
        assert_eq!(script_src(&resp), "script-src 'none'", "部分の応答にも CSP が付く");

        let tail = handle_request(&ctx, "/v.mp4", "", &range("bytes=-5"));
        assert_eq!(tail.headers().get("Content-Range").unwrap(), "bytes 995-999/1000");
        assert_eq!(&tail.body()[..], &data[995..]);

        let out = handle_request(&ctx, "/v.mp4", "", &range("bytes=1000-"));
        assert_eq!(out.status(), 416);
        assert_eq!(out.headers().get("Content-Range").unwrap(), "bytes */1000");

        // Range が無ければ全体を返し、部分で取り直せることを添える。
        let whole = handle_request(&ctx, "/v.mp4", "", &HeaderMap::new());
        assert_eq!(whole.status(), 200);
        assert_eq!(whole.body().len(), 1000);
        assert_eq!(whole.headers().get("Accept-Ranges").unwrap(), "bytes");
    }

    #[test]
    fn ranges_are_ignored_for_everything_but_media() {
        let d = tmp("range-img");
        std::fs::write(d.0.join("i.png"), [1u8; 50]).unwrap();
        let ctx = ctx_with(&d.0, Policy::default());
        let resp = handle_request(&ctx, "/i.png", "", &range("bytes=0-1"));
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.body().len(), 50);
    }

    #[test]
    fn a_video_over_the_whole_file_cap_still_plays_in_ranges() {
        let d = tmp("range-big");
        let f = d.0.join("big.mov");
        // 中身を書かずに大きさだけを伸ばす（APFS は疎なファイルにするので、書き込みは要らない）。
        let file = std::fs::File::create(&f).unwrap();
        file.set_len(ASSET_MAX_BYTES + 1).unwrap();
        drop(file);
        let ctx = ctx_with(&d.0, Policy::default());

        assert_eq!(handle_request(&ctx, "/big.mov", "", &HeaderMap::new()).status(), 404, "全体は上限で断る");
        let resp = handle_request(&ctx, "/big.mov", "", &range("bytes=0-"));
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body().len() as u64, RANGE_CHUNK_MAX, "1 回ぶんの上限で切る");
        assert_eq!(
            resp.headers().get("Content-Range").unwrap().to_str().unwrap(),
            format!("bytes 0-{}/{}", RANGE_CHUNK_MAX - 1, ASSET_MAX_BYTES + 1)
        );
        let end = ASSET_MAX_BYTES; // 最後の 1 バイト
        let last = handle_request(&ctx, "/big.mov", "", &range(&format!("bytes={end}-")));
        assert_eq!(last.status(), 206);
        assert_eq!(last.body().len(), 1);
    }

    #[test]
    fn media_and_pdf_name_their_types() {
        for (name, mime) in [
            ("a.pdf", "application/pdf"),
            ("a.MP4", "video/mp4"),
            ("a.m4v", "video/mp4"),
            ("a.mov", "video/quicktime"),
            ("a.webm", "video/webm"),
            ("a.mp3", "audio/mpeg"),
            ("a.wav", "audio/wav"),
            ("a.ogg", "audio/ogg"),
        ] {
            assert_eq!(guess_mime(Path::new(name)), mime, "{name}");
        }
    }
}
