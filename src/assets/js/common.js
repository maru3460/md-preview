// folder.js / toc.js などから共有するヘルパ群。<head> に inline され、
// window.MdCommon として公開する。各関数は scope（省略時は document）を受け取り、
// シェル（#preview-pane を持つアプリのページ）と、build_html で出す 1 枚もの
// （md の直開き・`--html` ダンプ）の両方を 1 つの実装で賄う。
(function() {
  // トップのフレームでなければ何もしない（理由は html.rs の PAGE_SCRIPTS）。
  if (window.top !== window) return;
  // 遅延ロードした <script> を URL 単位でメモ化する。mermaid/drawio の巨大ライブラリを
  // 必要になった時に 1 度だけ読み込むためのもの。
  // URL はスキームを書かずオリジン相対にする（examples/serve.rs 越しに http で
  // 開いた時もそのまま動く）。
  var cache = {};
  function loadLib(url) {
    if (cache[url]) return cache[url];
    cache[url] = new Promise(function(resolve, reject) {
      var s = document.createElement('script');
      s.src = url;
      s.onload = function() { resolve(); };
      s.onerror = function() { reject(); };
      document.head.appendChild(s);
    });
    return cache[url];
  }

  // 見出しテキストをアンカー用スラグへ変換する。記号を落とし空白をハイフン化。
  function slugify(text) {
    return (text || '')
      .toLowerCase()
      .replace(/[^\p{L}\p{N}\s-]/gu, '')
      .trim()
      .replace(/\s+/g, '-');
  }

  // 既存 id があればそれを返し、無ければスラグから一意な id を生成して付与する。
  // 同名見出しは -2 / -3 ... で一意化し、空スラグは 'h' にフォールバックする。
  function ensureHeadingId(h) {
    if (h.id) return h.id;
    var base = slugify(h.textContent);
    if (!base) base = 'h';
    var id = base;
    var n = 2;
    while (document.getElementById(id)) {
      id = base + '-' + (n++);
    }
    h.id = id;
    return id;
  }

  function ensureHeadingIds(scope) {
    var root = scope || document;
    root.querySelectorAll('h1,h2,h3,h4,h5,h6').forEach(function(h) {
      ensureHeadingId(h);
    });
  }

  // 本文の中に居るが、本文の文字ではないもの（アプリが足した UI）。コピーの写しから外す。
  // 選択即コピー（mirrorMarkdown）とコードブロックの Copy で共有する。ファイル名の行（.code-filename）は、mirrorMarkdown がフェンスの情報文字列を
  // 読んでから自分で外すので、ここには入れない。
  var NOT_BODY_TEXT = '.copy-btn, .md-cmt-badge, .md-cmt-embed, .md-cmt-badge-holder, .source-gutter';

  // 各コードブロックを .code-wrapper で包み Copy ボタンを差し込む。多重付与は防ぐ。
  function addCopyButtons(scope) {
    var root = scope || document;
    root.querySelectorAll('pre > code').forEach(function(code) {
      var pre = code.parentNode;
      if (pre.classList.contains('mermaid')) return;
      var wrapper;
      if (pre.parentNode && pre.parentNode.classList && pre.parentNode.classList.contains('code-wrapper')) {
        wrapper = pre.parentNode;
      } else {
        wrapper = document.createElement('div');
        wrapper.className = 'code-wrapper';
        pre.parentNode.insertBefore(wrapper, pre);
        wrapper.appendChild(pre);
      }
      if (wrapper.querySelector(':scope > .copy-btn')) return;
      var btn = document.createElement('button');
      btn.className = 'copy-btn';
      btn.type = 'button';
      btn.setAttribute('aria-label', 'Copy code');
      btn.textContent = 'Copy';
      btn.addEventListener('click', function() {
        // コメントのバッジ/埋め込みカードは <code> の中に入ることがある（ソースビューの
        // 行構造）ので、複製から取り除いてから読む。行包みは textContent を不変に保つ
        // ため、コード本文はこれで元ソースのまま取れる。
        var clone = code.cloneNode(true);
        clone.querySelectorAll(NOT_BODY_TEXT).forEach(function(n) { n.remove(); });
        copyText(clone.textContent, function() {
          btn.textContent = 'Copied';
          btn.classList.add('copied');
          setTimeout(function() {
            btn.textContent = 'Copy';
            btn.classList.remove('copied');
          }, 1200);
        }, function() {
          btn.textContent = 'Failed';
          setTimeout(function() { btn.textContent = 'Copy'; }, 1200);
        });
      });
      wrapper.appendChild(btn);
    });
  }

  // .source-view（.md 以外のソース表示）に行番号ガターを付ける。多重付与は防ぐ。
  // ガターは .source-main 内で <pre> の兄弟として置くので hljs のハイライトには触れない。
  // こちらは 1 本のテキストで出す簡易版で、行を包まなかった巨大ファイル専用。
  // 包んだソースの番号は wrapSourceLines が 1 行 1 セルで組む（行間に何か挟まっても
  // ずれないようにするため。下の buildSrcGutter / syncSrcGutter）。
  function addLineNumbers(scope) {
    var root = scope || document;
    root.querySelectorAll('.source-main').forEach(function(main) {
      if (main.querySelector(':scope > .source-gutter')) return;
      var code = main.querySelector('code');
      if (!code || (code.dataset && code.dataset.srcWrapped)) return;
      // 末尾の改行は「余分な空行」なので数えない（textContent は hljs 適用後も不変）。
      var text = code.textContent.replace(/\n$/, '');
      var count = text.split('\n').length;
      var nums = new Array(count);
      for (var i = 0; i < count; i++) nums[i] = i + 1;
      var gutter = document.createElement('div');
      gutter.className = 'source-gutter';
      gutter.setAttribute('aria-hidden', 'true');
      gutter.textContent = nums.join('\n');
      main.insertBefore(gutter, main.firstChild);
    });
  }

  // ── ソースビューの 1 行 1 要素化 ──────────────────────────────
  // hljs は複数行にまたがる <span>（文字列・ブロックコメント）を出すので、出力を単純に
  // \n で切ると開き/閉じタグの対応が壊れる。行末で開いている <span> を全部閉じ、次の行頭で
  // 同じ <span> を開き直す（浅い複製を入れ子に積み直す）。
  //
  // 文字列の HTML に直して innerHTML へ入れ直すことはしない。サーバのソースビューでも、
  // 入れ直しはそれまでに塞いだもの（docguard.js）を経ずに要素を作り直す道になる。
  // `<style>` の中身は直列化でエスケープされないので、CSS の文字列に書いた `\3c /style>` が
  // 本物の `</style>` として読み直され、続きが `<link>` や popover の要素になる。
  // 既にある節点を複製して並べ替えるだけなら、何も読み直さない。
  // <span> 以外の要素は（サーバのソースビューには出ないが）包みを捨てて中の文字だけ残す。
  function splitHighlightedRows(code) {
    var rows = [];
    var row = null;
    var open = [];     // 元の <code> の中で、いま中にいる <span>（外側から）
    var clones = [];   // 今の行に積んだ、open の浅い複製
    function cur() { return clones.length ? clones[clones.length - 1] : row; }
    function startRow() {
      row = document.createElement('div');
      rows.push(row);
      clones = [];
      for (var i = 0; i < open.length; i++) {
        var c = open[i].cloneNode(false);
        cur().appendChild(c);
        clones.push(c);
      }
    }
    function walk(node) {
      for (var n = node.firstChild; n; n = n.nextSibling) {
        if (n.nodeType === 3) {
          var segs = n.data.split('\n');
          for (var i = 0; i < segs.length; i++) {
            if (i > 0) { row.appendChild(document.createTextNode('\n')); startRow(); }
            if (segs[i]) cur().appendChild(document.createTextNode(segs[i]));
          }
        } else if (n.nodeType === 1 && n.localName === 'span') {
          var c = n.cloneNode(false);
          cur().appendChild(c);
          open.push(n);
          clones.push(c);
          walk(n);
          open.pop();
          clones.pop();
        } else if (n.nodeType === 1) {
          walk(n);
        }
      }
    }
    startRow();
    walk(code);
    return rows;
  }

  // ソースビュー（raw トグル・非 md ファイル）の <code> を「1 行 = 1 <div>」に包み直す。
  // 行コメントの埋め込み（カードを行の直後に兄弟挿入する）を成立させるための構造で、
  // comment.js の行ユニット（[data-src-line]）がそのまま乗る。
  //
  // - 各行の末尾に実際の改行をテキストとして残す。「<code> の textContent は元ソースの
  //   まま」という既存の前提（引用・選択コピー・検索・ガターの行数え）を保つため。
  //   空行も改行 + 行番号の ::before で 1 行分の高さを持つ。
  // - 行数が閾値を超えるソースは包まない（従来の 1 本 pre + ガターのまま。行コメント
  //   不可）。閾値はサーバ（request.rs の HIGHLIGHT_MAX_LINES = 10,000）と同じ規模。
  //   バイト側の閾値はここには持ち込まない——1MB 超でも行数が少ないファイル（ログ等）は
  //   色なしで包めば行コメントできる。
  // - 包むのはサーバが作ったソースビューだけ（isAppSourceMain）。md の本文に同じクラスの
  //   入れ物を書かれても、行の包み直し・ガター・幅の観測の対象にしない。
  var SRC_WRAP_MAX_LINES = 10000;

  // サーバが作ったソースビューの .source-main か。`?file=` / `?raw=` の応答でソースを出すときは、
  // 包み（`.markdown-body.source-page`）の最初の子に `.source-view` を置き、その直下に
  // `.source-main` を置く（request.rs の source_view_html）。包みは本文ペインの最初の子
  // （MdDocGuard.fill が直下を 1 つに畳む）。md の本文は `source-page` の付かない包みに入るので、
  // ここには当たらない。
  // Why not `.source-main` で探す: 本文に同じクラスの入れ物と、hljs が済んだ印
  // （data-highlighted）を付けた <code> を書かれると、文書の中身をアプリの処理に通してしまう。
  function isAppSourceMain(main) {
    var view = main && main.parentElement;
    var page = view && view.parentElement;
    var pane = getRegions().pane;
    return !!(page && pane && page.parentElement === pane && pane.firstElementChild === page &&
      page.firstElementChild === view && view.classList.contains('source-view') &&
      page.classList.contains('source-page') && page.classList.contains('markdown-body') &&
      main.classList.contains('source-main'));
  }

  function wrapSourceLines(scope) {
    var root = scope || document;
    root.querySelectorAll('.source-main').forEach(function(main) {
      if (!isAppSourceMain(main)) return;
      var code = main.querySelector(':scope > pre > code');
      if (!code || (code.dataset && code.dataset.srcWrapped)) return;
      var text = code.textContent;
      var hadTrailingNL = /\n$/.test(text);
      // 行数の先読み。閾値超過なら分割ごとスキップする。
      var count = 0;
      for (var p = -1; (p = text.indexOf('\n', p + 1)) !== -1;) count++;
      if (count + (hadTrailingNL ? 0 : 1) > SRC_WRAP_MAX_LINES) return;
      var rows = splitHighlightedRows(code);
      // 末尾改行の後ろの空要素は行ではない（ガターと同じ数え方に揃える）。
      // 最終行の改行は元ソースにあった時だけ付く（textContent 不変を守る）。
      if (hadTrailingNL) rows.pop();
      for (var i = 0; i < rows.length; i++) {
        rows[i].className = 'md-src-row';
        rows[i].setAttribute('data-src-line', String(i + 1));
      }
      code.replaceChildren.apply(code, rows);
      code.dataset.srcWrapped = '1';
      // 行番号の桁数を CSS 変数で渡す（ガターの幅がこれで決まる）。main に置くのは、
      // ガターが code の外（兄弟）にいて、code に置いた変数を読めないため。
      main.style.setProperty('--md-gutter-ch', String(String(rows.length).length));
      buildSrcGutter(main, rows.length);
      // 最長行の幅を配る。行の塗り・帯を全行この幅（min-width）に揃えるため——
      // CSS の 100% は可視幅（code = スクローラ）にしかならず、横スクロールすると
      // 短い行の塗りが途中で切れる。コンテンツ幅はフォント固定なのでリサイズ不変。
      // ガターを入れた後に測る。先に測ると、ガターぶん狭まる前の可視幅が焼き付いて、
      // はみ出していないファイルにもガター幅ぶんの横スクロールが出る。
      code.style.setProperty('--md-src-content-w', code.scrollWidth + 'px');
      observeSrcCode(code);
      scheduleGutterSync();
    });
  }

  // ── 行番号のガター（横スクローラの外の 1 カラム） ──────────────────
  // 番号を行の中（::before）に置くと、横スクロールで流れないようにするための sticky が
  // 行数ぶん必要になり、スクロールのたびに全部の貼り付き位置が解き直されて重い
  // （3073 行のソースで、縦スクロール 30 回ぶんのレイアウトが 992ms。外に出すと 30ms）。
  // 外に出すぶん、縦位置は自分で合わせる（syncSrcGutter）。
  function buildSrcGutter(main, count) {
    var old = main.querySelector(':scope > .source-gutter');
    if (old) old.remove();
    var gutter = document.createElement('div');
    // aria-hidden は飾りの印であると同時に、検索（search.js）と選択コピー
    // （mirrorMarkdown）から番号を外す印でもある。外すと数字が本文に混ざる。
    gutter.className = 'source-gutter source-gutter-rows';
    gutter.setAttribute('aria-hidden', 'true');
    var cells = new Array(count);
    for (var i = 0; i < count; i++) {
      // data-src-line は付けない。コメントの錨（[data-src-line]）として拾われて、
      // 番号のセルに 💬 が付いたりカーソルが乗ったりしてしまう。
      cells[i] = '<div class="src-num">' + (i + 1) + '</div>';
    }
    gutter.innerHTML = cells.join('');
    main.insertBefore(gutter, main.firstChild);
  }

  // 行と行の間に何か（コメントカード）が挟まったぶん、番号の側にも同じ隙間を空ける。
  // 挟まっているものの正体も高さも見ない——実際に空いた距離だけを測る。こうしておくと
  // カードが折り返しで伸びても、2 件並んでも、この先べつの物が挟まっても同じ式で合う。
  function syncSrcGutter(scope) {
    var root = scope || document;
    root.querySelectorAll('.source-main').forEach(function(main) {
      var gutter = main.querySelector(':scope > .source-gutter-rows');
      var code = main.querySelector('pre code[data-src-wrapped]');
      if (!gutter || !code) return;
      var cells = gutter.children;
      var prev = gutter.__mdGaps || [];
      var boxes = code.querySelectorAll('.md-cmt-embed');
      // 速い道: 何も挟まっていないなら行は詰まっている。前回空けたぶんを畳んで終わり。
      if (!boxes.length) {
        prev.forEach(function(i) { if (cells[i]) cells[i].style.marginBottom = ''; });
        gutter.__mdGaps = [];
        return;
      }
      // 測る（読み）と空ける（書き）を分ける。1 行ずつ測っては書くと、そのたびに
      // レイアウトを取り立てることになる。
      var gaps = [];
      boxes.forEach(function(box) {
        var above = box.previousElementSibling;
        while (above && !above.classList.contains('md-src-row')) above = above.previousElementSibling;
        var below = box.nextElementSibling;
        while (below && !below.classList.contains('md-src-row')) below = below.nextElementSibling;
        // 最終行の下に出たカードは、番号を押し下げる相手がいないので何もしない。
        if (!above || !below) return;
        var i = parseInt(above.dataset.srcLine, 10) - 1;
        if (!(i >= 0) || !cells[i]) return;
        // 端数まで測る。offsetTop / offsetHeight は整数に丸まるので、1 行 20.15px の
        // ような高さだと隙間が 1px ずれ、カードより下の番号が全部そのぶん狂う。
        gaps.push([i, below.getBoundingClientRect().top - above.getBoundingClientRect().bottom]);
      });
      var now = gaps.map(function(g) { return g[0]; });
      prev.forEach(function(i) { if (now.indexOf(i) < 0 && cells[i]) cells[i].style.marginBottom = ''; });
      gaps.forEach(function(g) { cells[g[0]].style.marginBottom = g[1] + 'px'; });
      gutter.__mdGaps = now;
    });
  }

  // 行に対応するガターのセル。コメントの 💬 バッジを番号の上に載せる（comment.js）。
  function srcGutterCell(row) {
    var main = row.closest && row.closest('.source-main');
    var gutter = main && main.querySelector(':scope > .source-gutter-rows');
    var i = parseInt(row.dataset.srcLine, 10) - 1;
    return gutter && i >= 0 ? gutter.children[i] : null;
  }

  var gutterQueued = false;
  function scheduleGutterSync() {
    if (gutterQueued) return;
    gutterQueued = true;
    // 挿さった直後のカードはまだ高さを持たないので、1 フレーム待ってから測る。
    requestAnimationFrame(function() { gutterQueued = false; syncSrcGutter(document); });
  }

  // カードの高さは窓幅（折り返し）や編集で変わる。code の高さが動いたら測り直す
  // ——隙間を空けるのはガター側なので、これが自分を呼び戻すことはない。
  var srcResize = typeof ResizeObserver === 'function'
    ? new ResizeObserver(scheduleGutterSync) : null;
  var srcObserved = [];
  window.addEventListener('resize', scheduleGutterSync);

  // ResizeObserver は観測先を強く掴むので、本文の差し替えで切り離された <code> を
  // 外さないと、ファイル切替や ⌘R のたびに数千行ぶんの DOM が観測対象として残る。
  function observeSrcCode(code) {
    if (!srcResize) return;
    srcObserved = srcObserved.filter(function(el) {
      if (el.isConnected) return true;
      srcResize.unobserve(el);
      return false;
    });
    srcResize.observe(code);
    srcObserved.push(code);
  }

  // scope 内のコードブロックを構文ハイライトする。hljs.highlightAll() は毎回
  // document 全体を舐めるので、差し替えた範囲だけに絞る。二重適用は hljs が付ける
  // data-highlighted で防ぐ（再適用は警告が出るうえ無駄）。
  function highlightIn(scope) {
    if (!window.hljs) return;
    var root = scope || document;
    root.querySelectorAll('pre code').forEach(function(code) {
      if (code.dataset && code.dataset.highlighted) return;
      try { hljs.highlightElement(code); } catch (e) {}
    });
  }

  // 本文（またはプレビュー枠）を差し替えた直後の後処理をまとめて行う。
  //
  // 差し替えの経路は 初回描画 / ホットリロード / ファイル切替 / raw / diff の 5 つ
  // あり、以前はそれぞれが同じ並びを書き写していた（しかも微妙に食い違っていた）。
  // 後処理を 1 つ足すときに 5 箇所を思い出す必要があったので、ここに集約する。
  //
  // 中身の種類（md / ソース / 差分）で分岐しないのは、各処理が「対象が無ければ
  // 何もしない」ように書けているため。差分に mermaid は無いし、ソースビューに見出しは
  // 無い。分岐を増やすより、無いものを黙って飛ばす方が経路ごとの差を生まない。
  //
  // opts.onLinkClick … iframe 内のリンクを親のプレビュー遷移へ回す（folder のみ）。
  //   受けるのは clickedLink の結果と iframe の文書
  // 本文（プレビュー枠）の差し替え回数。ファイル切替・raw/diff の切替・ホットリロードの
  // どれで入れ替わっても増える。「差し替えがもう起きたか」を待ちたい側（コメントのジャンプ）が
  // 見る——currentFile() は差し替えの前に切り替わるので、名前だけでは判断できない。
  var bodySwaps = 0;

  function hydrate(scope, opts) {
    bodySwaps++;
    var o = opts || {};
    var root = scope || document;
    // 本文を入れる経路は MdDocGuard.fill で入れて塞いである。fill を通らずに入った分の
    // 受け皿で、塞ぎ済みの `<style>` は二重に包まない。
    if (window.MdDocGuard) MdDocGuard.guard(root);
    ensureHeadingIds(root);
    highlightIn(root);
    wrapSourceLines(root);
    addCopyButtons(root);
    addLineNumbers(root);
    runMermaid(root);
    runDrawio(root);
    wireHtmlFrames(root, o);
    // 差し替えで消えた/変わったものを、それぞれの持ち主に作り直させる。
    if (window.MdSearch) { MdSearch.reset(); MdSearch.init(root); }
    if (window.MdToc) MdToc.refresh();
    // コメントの真実は JS 配列側にあるので、マーカーを貼り直す。
    if (window.MdComment) MdComment.reanchor();
  }

  // scope 内に mermaid 図があれば lib を遅延ロードして描画する。
  function runMermaid(scope) {
    var root = scope || document;
    var nodes = root.querySelectorAll('pre.mermaid');
    if (!nodes.length) return;
    loadLib('/__lib/mermaid.min.js').then(function() {
      if (typeof mermaid === 'undefined') return;
      if (!mermaid.__mdInit) {
        var ap = window.MD_APPEARANCE || 'auto';
        var dark = ap === 'dark' || (ap === 'auto' && window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches);
        // strict: `click … call` を結び付けず、`click … href` の `javascript:` も落とし、
        // 描いた SVG 全体をもう一度 DOMPurify に通す。loose だと、AI に書かせた図のクリック
        // から文書の JS が動く（ラベルの HTML はどちらでも DOMPurify を通る）。図の側
        // （`%%{init}%%` / frontmatter）からは mermaid が securityLevel の上書きを拒むので、
        // ここで決めた値が最後まで効く。
        //
        // secure に並べた鍵は、図の側から変えられない（mermaid が黙って捨てる）。既定の並び
        // （先頭 6 つ）は渡すと置き換わるので書き直す。足したのは CSS の文字列をそのまま図の
        // <style> へ流し込む鍵: themeCSS は規則ごと入る。fontFamily / altFontFamily は
        // `:root { --mermaid-font-family: … }` の値の位置へ入り、mermaid は括弧の釣り合い
        // しか見ないので、`x; @font-face { … }` と入れ子の at-rule を書ける（CSS を組む
        // ときに外へ出される）。図の <style> は本文の CSS の組み直し（docguard.js）より
        // 後に描かれるので、そこを通らない。@font-face を書かれると、アプリの UI の字形まで
        // 差し替わる（fontFamily は実測で通った。altFontFamily は今の版では図の側から通らなかったが、
        // 同じ形で CSS に入るので並べて止める）。
        // Why not themeVariables も止める: 色やフォント名を図ごとに変える普通の使い道が
        // あり、値は mermaid が英数字と少しの記号（括弧の { } を含まない）に絞るので、
        // 規則は書けない。
        mermaid.initialize({
          startOnLoad: false, theme: dark ? 'dark' : 'neutral', securityLevel: 'strict',
          secure: ['secure', 'securityLevel', 'startOnLoad', 'maxTextSize', 'suppressErrorRendering', 'maxEdges',
                   'themeCSS', 'fontFamily', 'altFontFamily']
        });
        mermaid.__mdInit = true;
      }
      // 図の <style> は classDef / style の文字列から組まれ、`&` を通じて図の外（サイドバーや
      // タブ）を指す規則にもなる。差し込まれた直後（postRenderCallback は innerHTML の
      // 代入と同じ同期の流れで呼ばれる）に、その図の SVG の中にだけ効くよう組み直す。
      // 描き終わってからの見回りは、途中で投げて呼ばれなかった図の取りこぼし用。
      // Why not 本文の枠（.markdown-body）に閉じる: 図の CSS が本文の他の要素や別の図に
      // 効いてしまう。図ごとに閉じれば、図の見た目を変えられるのはその図の中だけになる。
      // 描く途中（mermaid が寸法を測るために body の末尾へ仮に置く間）は閉じられない。
      var scopeDiagrams = function(id) {
        Array.prototype.forEach.call(nodes, function(node) {
          var svg = node.querySelector(':scope > svg');
          if (!svg || (id && svg.id !== id)) return;
          // id の無い SVG は根を指せないので、scopeStyleTo が空にする。
          var sel = svg.id ? '#' + CSS.escape(svg.id) : '';
          svg.querySelectorAll('style').forEach(function(st) { MdDocGuard.scopeStyleTo(st, sel); });
          // 描いた図には本文と同じ掃除もかける。図の要素は本文の掃除（hydrate の guard）より
          // 後に作られるので、DOMPurify が残した popover などがそのまま入ってくる。
          // `<style>` は上で図に閉じ済みなので、guard は二重に包まない。
          MdDocGuard.guard(svg);
        });
      };
      var sweep = function() { scopeDiagrams(null); };
      try {
        Promise.resolve(mermaid.run({ nodes: nodes, postRenderCallback: scopeDiagrams })).then(sweep, sweep);
      } catch (e) { sweep(); }
    }).catch(function() {});
  }

  // scope 内に draw.io 図があれば lib を遅延ロードして描画する。
  // GraphViewer.processElements() はページ全体を対象にするため scope は存在チェックのみに使う。
  function runDrawio(scope) {
    var root = scope || document;
    var nodes = root.querySelectorAll('.mxgraph');
    if (!nodes.length) return;
    // 数式（MathJax）は読み込ませない。drawio は読み込んだ直後に `Editor.initMath()` を呼び、
    // `window.MathJax` が未定義のときだけ `DRAW_MATH_URL + "/startup.js"` の script を足す。
    // 先に空の MathJax を置けば、その一式（script の追加ごと）を飛ばす。図を描く側は
    // `MathJax.typeset` が関数かどうかを見てから使うので、空のままで数式の処理だけが止まる。
    // Why not 読み込み先を 404 に向けるだけ: script は足されるので、CSP が図のあるページごとに
    // 違反を 1 件出す（止まるのは同じでも、本物の違反と見分けがつかなくなる）。
    // 図の中の数式は描かれない（`$…$` はそのまま文字で出る）。
    if (typeof window.MathJax === 'undefined') window.MathJax = {};
    // 読み込み先は念のため 404 の場所へ向けたままにする。版が変わって上の判定が変わったとき、
    // 既定の `math4/es5`（開いたフォルダの中）を読みにいかないように（空文字は既定値に戻る）。
    window.DRAW_MATH_URL = '/__lib/none';
    // initMath を飛ばすと `Editor.MathJaxRender` も定義されない。数式付きの図を SVG に
    // 書き出す経路（Graph.getSvg）が確かめずに呼ぶので、何もしない関数を置いてから描かせる。
    // drawio は読み込みの最後にこれがあれば processElements の代わりに呼ぶので、描くのもここ。
    window.onDrawioViewerLoad = function() {
      if (typeof Editor !== 'undefined' && typeof Editor.MathJaxRender !== 'function') {
        Editor.MathJaxRender = function() {};
      }
      if (typeof GraphViewer !== 'undefined') GraphViewer.processElements();
    };
    // 描いた図にも本文と同じ掃除をかける。drawio は図の XML のラベル（HTML 可）から要素を
    // 作り、ページの切り替え・レイヤーの表示などで描き直すので、描き終わりの 1 回では
    // 足りない。入れ物ごとに見張り、中身が変わるたびに掃除する。
    Array.prototype.forEach.call(nodes, guardDrawio);
    loadLib('/__lib/drawio-viewer.min.js').then(function() {
      if (typeof GraphViewer === 'undefined') return;
      try { GraphViewer.processElements(); } catch (e) {}
      Array.prototype.forEach.call(nodes, function(node) { MdDocGuard.guard(node); });
    }).catch(function() {});
  }

  // drawio の図の入れ物を見張り、足された要素と付いた属性を本文と同じく掃除する。
  // MutationObserver の知らせはマイクロタスクで来るので、残った属性が押される前に外れる。
  // 入れ物が本文の差し替えで外れれば、見張りごと捨てられる（入れ物しか掴んでいない）。
  var drawioWatched = new WeakSet();
  function guardDrawio(node) {
    if (drawioWatched.has(node) || typeof MutationObserver === 'undefined') return;
    drawioWatched.add(node);
    new MutationObserver(function() { MdDocGuard.guard(node); }).observe(node, {
      childList: true, subtree: true, attributes: true,
      attributeFilter: MdDocGuard.DROP_ATTRS.concat(['name', 'id'])
    });
  }

  // ⌘A で本文（.markdown-body）だけを全選択する。ページ全体（サイドバーや
  // フロントマター外の UI）を巻き込まないようにするためのもの。
  // キーの割り当てと「入力欄では譲る」判定は keymap.js 側が持つ。
  function selectBody() {
    var body = document.querySelector('.markdown-body');
    if (!body) return;
    var sel = window.getSelection();
    if (!sel) return;
    var range = document.createRange();
    range.selectNodeContents(body);
    sel.removeAllRanges();
    sel.addRange(range);
  }

  // ウィンドウを閉じる（⌘W）。Rust 側が IPC を受けて CloseRequested に流す。
  function closeWindow() {
    if (window.ipc) window.ipc.postMessage('close');
  }

  // `#id` 形式のリンクをページ内スクロールに変える。該当する形なら true を返し、
  // イベントを渡していれば preventDefault する。
  function scrollToAnchor(href, e) {
    if (!href || href.charAt(0) !== '#') return false;
    if (e) e.preventDefault();
    var target = document.getElementById(decodeURIComponent(href.slice(1)));
    if (target) target.scrollIntoView({ behavior: 'smooth' });
    return true;
  }

  // ── パスと URL ────────────────────────────────────────────────
  // 「識別子」は ?file= / ?raw= / ?dir= / タブ・ツリーが持つ文字列で、**常に絶対パス**。
  // root の内も外も同じ形なので、root が動いても同じファイルは同じ識別子のまま
  // （タブの同一判定は文字列一致なので、ここに 2 つ目の形を混ぜるとタブが二重化する）。
  // Rust 側 urlpath.rs の `file_id` と同じ規則。
  //
  // URL は別の名前空間で、root 配下なら `/docs/a.md`、外なら `/__abs/...`。本文中の
  // href / src はサーバが既にこちらへ畳んである（相対パスの基準は root ではなく
  // 開いているファイルの場所）。ここが持つのはその逆変換（urlToId）、サーバを通らない
  // 経路（iframe 内の相対リンク）のための解決、そして画面に出す名前（idToDisplay）。

  var ABS_PREFIX = '/__abs/';

  function rootDir() { return window.MD_ROOT_DIR || ''; }

  // 絶対パスの `.` / `..` を畳む。
  function normalizeAbs(abs) {
    var parts = [];
    abs.split('/').forEach(function(seg) {
      if (seg === '' || seg === '.') return;
      if (seg === '..') { parts.pop(); return; }
      parts.push(seg);
    });
    return '/' + parts.join('/');
  }

  // root 配下の識別子に共通する接頭辞。`md /` では root 自身が "/" なので、
  // 素朴に root + '/' と書くと "//" になって配下が 1 つも一致しなくなる。
  function rootPrefix() {
    var root = rootDir();
    if (!root) return '';
    return root === '/' ? '/' : root + '/';
  }

  // 識別子が root の外を指しているか。ホットリロードの個別監視（loadPreview）と、
  // ツリーのハイライト（revealFile）が「ツリーに行が無い」を判定するのに使う。
  function isOutsideRoot(id) {
    var pre = rootPrefix();
    return !pre || !id || id.indexOf(pre) !== 0;
  }

  // ── 送り手の名乗り（#68） ──────────────────────────────────────
  // パイプ入力の識別子 → { title, description, note }。起動時のぶんは MD_ORIGINS、
  // 転送で届いたぶんは Rust が開く直前に setOrigin で渡す。ベルの行も自分の名乗りを
  // 持っていて、受け取った時にここへ写す（ベルから開いたパイプ入力のタブの名前）。
  //
  // 結び付けるのはパイプ入力だけ。`--notify` で届いた実ファイルの名乗りはベルの行が
  // 持つ（MdNotify.originOf）——ファイルは自分の名前を持っていて、タブ名だけ
  // 差し替えてもツリーから開き直せば元に戻る。帯の note はベルから開いたタブにだけ
  // 出す（folder.js の renderOriginBand）。
  var origins = {};

  // パイプ入力を実体化した一時ファイルか。形は `$TMPDIR/md-stdin-<何か>/stdin.md`
  // （Rust の `app_config::spool_stdin`）。親が `$TMPDIR` であることまで見るのは
  // Rust の門（`owned_stdin_dir`）と揃えるため。名前の形だけで判定すると、
  // `~/proj/md-stdin-old/stdin.md` という実ファイルが `stdin.md` と名乗り出す。
  function isStdinId(id) {
    var tmp = window.MD_STDIN_DIR;
    var spool = window.MD_STDIN_PREFIX;
    if (!tmp || !spool || !id) return false;
    var head = tmp.replace(/\/$/, '') + '/';
    if (String(id).indexOf(head) !== 0) return false;
    var segs = String(id).slice(head.length).split('/');
    return segs.length === 2 && segs[0].indexOf(spool) === 0 && segs[1] === 'stdin.md';
  }

  function setOrigin(ids, o) {
    if (!o) return;
    (ids || []).forEach(function(id) { if (isStdinId(id)) origins[id] = o; });
  }

  function originOf(id) { return (id && origins[id]) || null; }

  (window.MD_ORIGINS || []).forEach(function(pair) { setOrigin([pair[0]], pair[1]); });

  // 識別子 → 画面に出す名前。root 配下なら root 相対、外なら絶対パスのまま。
  // パイプ入力だけは別で、名乗った `--title`、無ければ `stdin.md` を返す。一時ファイルの
  // 置き場所は窓が閉じれば消えるし、送り手はその存在を知らないので、どこに出しても
  // 役に立たない（#68）。番号などを補って見分けを付けることはしない。
  // ⌘P の行・「相対パスをコピー」・コメントパネルのラベルがこれを通る。識別子そのものを
  // 出すと、どの行にも自分のホームパスが並び、あいまい検索がそこにヒットする。
  // Rust 側の対は `urlpath::display_id`。root 自身を渡されたときに空文字を返さない
  // のは、名前の無いラベルを画面に出さないため（Rust 側もそれに合わせてある）。
  function idToDisplay(id) {
    if (!id) return '';
    if (isStdinId(id)) {
      var o = originOf(id);
      return (o && o.title) || 'stdin.md';
    }
    if (isOutsideRoot(id)) return id;
    // root 自身を渡されると剥いだ残りが空になる。名前の無いラベルは画面に出せない
    // ので識別子のまま返す（Rust 側 `display_id` も同じ）。
    return id.slice(rootPrefix().length) || id;
  }

  // 本文の href / src（サーバが畳んだ絶対 URL）を識別子へ戻す。
  function urlToId(url) {
    var p = url;
    try { p = decodeURIComponent(url); } catch (_) {}
    if (p.indexOf(ABS_PREFIX) === 0) return normalizeAbs('/' + p.slice(ABS_PREFIX.length));
    return normalizeAbs(rootDir() + '/' + p);
  }

  // 開いているファイル（識別子）を基準に、相対パスを識別子へ解決する。
  // 先頭 `/` は「サイトルート = root」を指す URL なので urlToId と同じ扱い。
  function resolvePath(baseId, rel) {
    if (!rel) return baseId;
    if (rel.charAt(0) === '/') return urlToId(rel);
    var dir = normalizeAbs(baseId).replace(/\/[^/]*$/, '');
    return normalizeAbs(dir + '/' + rel);
  }

  // 横スクロールする表(.table-wrap)の上でホイールを回すと、横にまだ動かせる間は
  // ブラウザがホイールを横スクロールに吸ってしまい、ページの縦スクロールが止まる。
  // 縦方向主体のホイールは表に吸わせず、実際のスクロール親を自前で縦に動かして回避する。
  // 横方向主体(trackpad 横フリック / Shift+ホイール)は既定の横スクロールに任せる。
  function tableWheel(e) {
    var wrap = e.target && e.target.closest && e.target.closest('.table-wrap');
    if (!wrap) return;
    // 横あふれが無い表は問題が起きないので一切介入しない(ネイティブの慣性を保つ)。
    if (wrap.scrollWidth <= wrap.clientWidth) return;
    if (Math.abs(e.deltaY) <= Math.abs(e.deltaX)) return;
    // スクロール主体はシェルでは #preview-pane、1 枚ものでは document。
    var sc = wrap.closest('#preview-pane') || document.scrollingElement || document.documentElement;
    var unit = e.deltaMode === 1 ? 16 : (e.deltaMode === 2 ? sc.clientHeight : 1);
    sc.scrollTop += e.deltaY * unit;
    e.preventDefault();
  }
  document.addEventListener('wheel', tableWheel, { passive: false });

  // iframe（.html-frame）で描画した html は、フォーカスが iframe 内にあると親 document
  // のショートカット（Cmd+W/R/F 等）が届かなくなる。iframe は同一オリジン（sandbox 無し）
  // なので、内部の keydown を親へ転送して既存のグローバルハンドラを効かせる。
  // 相対リンクは opts.onLinkClick に委ね、true が返れば iframe 内遷移を止める
  // （親のプレビュー遷移に回してサイドバー等の状態を同期させる）。
  // "rgb(r, g, b)" の明度がしきい値超え（＝明るい色）か。パースできなければ false。
  function isLightColor(c) {
    var m = /rgba?\((\d+),\s*(\d+),\s*(\d+)/.exec(c || '');
    if (!m) return false;
    var lum = (0.299 * +m[1] + 0.587 * +m[2] + 0.114 * +m[3]) / 255;
    return lum > 0.5;
  }

  // iframe 要素の背景を、中身ドキュメントの実効キャンバス色に合わせる。
  // WebKit はサブフレームのスクロールバー・ガター（描画されない領域）を子のキャンバス色で
  // 塗らず、そこに iframe 要素の背景が透ける。固定の白だとダークページで「右端の白帯」に
  // なるため、中身の色へ追従させて帯を消す。中身は読むだけで書き換えない（忠実性を保つ）。
  function syncFrameBackground(frame) {
    // レイアウト・スタイル確定後に読むため 1 フレーム待つ。
    requestAnimationFrame(function() {
      try {
        var doc = frame.contentDocument;
        if (doc && doc.documentElement) {
          var isClear = function(c) { return !c || c === 'transparent' || c === 'rgba(0, 0, 0, 0)'; };
          // body → html の順で最初の非透明な背景色を採る（キャンバス背景の伝播順に合わせる）。
          var bg = doc.body ? getComputedStyle(doc.body).backgroundColor : '';
          if (isClear(bg)) bg = getComputedStyle(doc.documentElement).backgroundColor;
          if (isClear(bg)) {
            // 背景無指定（未装飾ページ）。中身の文字色の明暗から読みやすい地色を選ぶ
            // ＝ 明るい文字ならダーク地、暗い文字なら白地。color-scheme:dark 宣言ページで
            // 白帯が復活するのも、これで一緒に防げる。
            var probe = doc.body || doc.documentElement;
            bg = isLightColor(getComputedStyle(probe).color) ? '#1c1c1e' : '#ffffff';
          }
          frame.style.background = bg;
        }
      } catch (e) { /* cross-origin 等: 背景は CSS のフォールバックのまま */ }
      // 背景を確定させてから表示する（読み込み中の地色フラッシュを隠すため opacity:0→1）。
      frame.style.opacity = '1';
    });
  }

  // タブから戻ってきた読み位置を iframe の中へ戻す。
  //
  // 見えるようになってから動かす。opacity:0 のうちに中の文書をスクロールさせると、
  // WKWebView は動かした先を塗らないまま合成して、そこから下が真っ白になる
  // （実機だけで出る。手でスクロールし直すと直る＝塗り直しの取りこぼし）。
  // syncFrameBackground が次のフレームで opacity を開けるので、そのさらに次の
  // フレーム——中身が一度塗られたあと——で動かす。先頭が 1 フレーム見えるが、
  // opacity のフェード中なので移動は目に付かない。
  function restoreFrameScroll(frame) {
    var top = frame.__mdScrollTo;
    if (!top) return;
    requestAnimationFrame(function() {
      requestAnimationFrame(function() {
        // 消してから戻す ＝ iframe 内リンクで別の文書へ移った先へは持ち込まない。
        frame.__mdScrollTo = 0;
        try {
          var d = frame.contentDocument;
          var sc = d && (d.scrollingElement || d.documentElement);
          if (sc) sc.scrollTop = top;
        } catch (e) { /* cross-origin / 差し替え済み: 復元は諦める */ }
      });
    });
  }

  // クリックが決めたリンク。`a[href]`・`area[href]`・SVG の `a`（`href` / `xlink:href`）。
  // 返すのは { raw: 属性の生の値, url: doc の基準で解決した URL（解決できなければ null）,
  // own: url が窓の中のファイルを指すか }。リンクでなければ null。
  //
  // 窓の中のファイルを指すか（own）は、md の画面（この script が動いているトップの文書）と
  // スキーム・ホストが同じかで見る。
  // Why not doc の URL と比べる: `srcdoc` の iframe は URL が `about:srcdoc` で、相対リンクは
  // 親の文書の場所で解決されるので、窓の中のリンクが外部に見える。
  // Why not `URL.origin` で比べる: `mdpreview:` は特別なスキームではないので "null" になる。
  //
  // 要素のメソッドは親の prototype から呼ぶ（extmedia.js の冒頭と同じ理由。DOM clobbering）。
  var linkSel = 'a[href], area[href], a[*|href]';
  var XLINK_NS = 'http://www.w3.org/1999/xlink';
  var baseUriOf = Object.getOwnPropertyDescriptor(Node.prototype, 'baseURI').get;
  function clickedLink(e, doc) {
    var t = e.target;
    // 文字のノードから来ることは無いが、要素でなければ closest が無い。
    if (!t || t.nodeType !== 1) return null;
    var a = Element.prototype.closest.call(t, linkSel);
    if (!a) return null;
    var raw = Element.prototype.getAttribute.call(a, 'href');
    if (raw === null) raw = Element.prototype.getAttributeNS.call(a, XLINK_NS, 'href');
    if (raw === null) return null;
    var url = null, own = false;
    try {
      url = new URL(raw, baseUriOf.call(doc));
      own = url.protocol === location.protocol && url.host === location.host;
    } catch (err) { url = null; }
    return { raw: raw, url: url, own: own };
  }

  // iframe の中のクリックが、外部（http(s) と、`mailto:`・`vscode:` など他のアプリへ渡る
  // スキーム）へ移るリンクの決定なら、その URL。違えば null。
  //
  // 人が押したもの（isTrusted）の主ボタンだけ。文書の script（許しているとき）が click() で
  // ブラウザやメールを開けないように。修飾キーは見ない: ⌘ / ⇧ 付きは WebKit が新しい窓へ回し、
  // デリゲートが結局外へ開くので、ここで同じ扱いにしても結果は変わらない。
  // 文書の側が止めたクリック（defaultPrevented。自前の振り分けを持つページ）は開かない。
  //
  // 窓の中を指す http(s) は外部ではない（開発用サーバは http で配る。本番は mdpreview: なので、
  // http(s) は常に外部）。外部スキームのどれを開くか（許可リスト）は Rust の
  // navigation::open_url_decision が決める。ここで持たないのは、デリゲートの判定と線が
  // ずれないように。外へ渡らないスキーム（javascript: や無名の文書など）は拾わず、
  // 文書の側の振る舞いに任せる。
  var NOT_EXTERNAL = ['javascript:', 'about:', 'data:', 'blob:', 'file:', 'mdpreview:'];
  function frameExternalLink(e, doc) {
    if (!e.isTrusted || e.button !== 0 || e.defaultPrevented) return null;
    var link = clickedLink(e, doc);
    if (!link || !link.url || link.own) return null;
    var u = link.url;
    if (u.protocol === 'http:' || u.protocol === 'https:') return u.host ? u.href : null;
    if (NOT_EXTERNAL.indexOf(u.protocol) >= 0) return null;
    return u.href;
  }

  // `.html` の中の iframe（入れ子）にも、外部リンクを内線へ回す受け口を張る。入れ子の
  // フレームの移動も、それを抱える文書の CSP（frame-src）が移動の判定より手前で止めるので、
  // 拾わないと普通のリンクは押しても何も起きない。
  //
  // 見るのは同じ origin のフレームだけ（外部の iframe の中は読めないし、そこから外へは
  // 開かない。webview_delegate も送り元が外部のフレームなら開かない）。入れ子の中で動いた
  // 先の文書や、後から足された iframe は、load を捕捉の段で受けて張り直す（load は泡立たないが、
  // 祖先の捕捉には届く）。キーの転送は張らない（入れ子の中では今までどおり効かない）。
  var boundNestedDocs = new WeakSet();
  function bindNestedFrames(doc) {
    var listen = function(target, type, fn, capture) {
      EventTarget.prototype.addEventListener.call(target, type, fn, capture);
    };
    var bindChild = function(el) {
      var d;
      try { d = el.contentDocument; } catch (err) { return; }
      if (!d || boundNestedDocs.has(d)) return;
      boundNestedDocs.add(d);
      listen(d, 'click', function(e) {
        var url = frameExternalLink(e, d);
        if (!url || !window.ipc) return;
        e.preventDefault();
        window.ipc.postMessage('open-url:' + url);
      });
      bindNestedFrames(d);
    };
    listen(doc, 'load', function(e) {
      var t = e.target;
      if (t && t.nodeType === 1 && /^(IFRAME|FRAME|OBJECT)$/.test(t.nodeName)) bindChild(t);
    }, true);
    Array.prototype.forEach.call(
      Document.prototype.querySelectorAll.call(doc, 'iframe, frame, object'),
      bindChild);
  }

  var boundFrameDocs = new WeakSet();
  function bindFrame(frame, opts) {
    var doc;
    try { doc = frame.contentDocument; } catch (e) { return; } // 外部遷移などで cross-origin
    if (!doc) return;
    // 同一文書への二重バインドを防ぐ（load と即時バインドの両方が走る窓があるため）。
    // 文書が差し替われば(iframe内遷移)新しい doc は集合に無いので再バインドされる。
    // 印を doc のプロパティに置かないのは、`<img name=__mdBound>` で配線済みに見せかけ
    // られるため。同じ理由で、doc へのリスナーは prototype の addEventListener で張る。
    if (boundFrameDocs.has(doc)) return;
    boundFrameDocs.add(doc);
    var listen = function(type, fn, capture) {
      EventTarget.prototype.addEventListener.call(doc, type, fn, capture);
    };
    // 外部の読み込みを止めているとき、外部の画像などを「開く」リンクに置き換える（extmedia.js）。
    try { if (window.MdExtMedia) MdExtMedia.bindDoc(doc); } catch (e) {}

    // タブに残した読み位置へ戻す。ここまで待たないと中身の高さが決まらず、
    // clamp されて 0 に落ちる。実際に戻すのは restoreFrameScroll（数フレーム後）で、
    // 預けた値もそこで捨てる ＝ 戻し切る前に離れても readScroll がまだ拾える。
    syncFrameBackground(frame);
    restoreFrameScroll(frame);

    // iframe 内の mousedown / scroll は親 document には届かないので、contextmenu.js が
    // 「外側クリック / スクロールで閉じる」ために親へ張るリスナーが発火しない。
    // 開いたままになる右クリックメニューを、ここで明示的に閉じる（未オープン時は no-op）。
    listen('mousedown', function() {
      if (window.MdMenu) MdMenu.close();
    }, true);
    listen('scroll', function() {
      if (window.MdMenu) MdMenu.close();
    }, true);

    // 選択即コピー。iframe 内の mouseup も親には届かないので、ここで同じ口へ繋ぐ
    // （右クリックメニューやキー転送と同じ「親へ委譲」の形）。ここは親のスクリプト
    // なので、この先で叩く window.ipc / navigator はトップフレームのものになる。
    // frame も渡す。iframe 内の座標はその文書のビューポート基準なので、チェックの印を
    // 親の画面に出すには iframe の位置ぶん足す必要がある（右クリック転送と同じ換算）。
    // 文書の名前のすり替えで投げても、この先（キーの転送など）を止めない。
    try { if (window.MdAutoCopy) MdAutoCopy.bindDoc(doc, frame); } catch (e) {}

    listen('keydown', function(e) {
      // アプリ自身の ⌘/Ctrl ショートカット(r=raw / d=diff / t=toc / p=ファイル検索 /
      // b=ファイルツリー開閉 / w=close / f=検索)だけ親へ委譲する。
      // ⌘A(全選択)・⌘C 等は iframe のネイティブ動作に任せる。
      // ⌘F は MdSearch が iframe の document も走査するようになったので転送する
      // （WKWebView 自体は検索 UI を持たないので、転送しないと無反応になる）。
      var k = (e.key || '').toLowerCase();
      var isCmd = (e.metaKey || e.ctrlKey) &&
        (k === 'r' || k === 'd' || k === 't' || k === 'p' || k === 'b' || k === 'w' || k === 'f');
      var inField = isFieldEl(e.target);
      // ⌘1..⌘9（n 番目のタブ）も渡す。親の表は入力欄で譲るので、ここでも入力欄では渡さない。
      var isTabGoto = (e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && !inField &&
        /^[1-9]$/.test(e.key);
      var bare = !e.metaKey && !e.ctrlKey && !e.altKey && !inField;
      var overlay = isOverlayOpen();

      // コメント（#23）。html のレンダリング表示は本文が iframe なので、読んでいる間は
      // フォーカスが中にあるのが普通で、転送しないとコメントのキーが丸ごと死ぬ。
      //
      // 素キーの英字を転送する以上、上の `/` と同じ罠は残る——ページ側が同じキーを
      // 自前のショートカットに使っていると二重に発火する（MkDocs Material の n / p =
      // 前後ページ移動など）。`/` と違って**モード中だけ**なので、暴発しても「コメントを
      // 巡回しながらページも動く」で済み、キーを取り返す手段（Esc）も同時に持たせてある。
      // `c` だけはモードの外から押すキーなので、モードを見ずに渡す。
      //
      // キーの集合は keymap.js の comment-mode の 2 行と手で揃えている。`MdKeymap` から
      // 引かないのは、あちらの `match` が KeyboardEvent を受ける述語で、キーの一覧を
      // 名前で取り出す口を持っていないため（表に足したらここも直すこと）。
      var cmt = window.MdComment;
      var inMode = bare && !overlay && !!(cmt && cmt.isMode && cmt.isMode());
      // 行を掴めるときだけカーソル移動へ渡す。掴めない html（大きすぎて刻めなかった等）は
      // 下のスクロールのままにする。
      var isCmtCursor = inMode && !!(cmt.canAnchor && cmt.canAnchor()) &&
        ['j', 'J', 'k', 'K', 'Enter', 'ArrowDown', 'ArrowUp'].indexOf(e.key) >= 0;
      // 一覧は他ファイルのコメントも並ぶ横断インデックスなので、掴めない表示でも
      // 巡回・編集・削除・全部コピーは使わせる（#18）。
      var isCmtList = inMode && ['n', 'p', 'e', 'x', 'X', 'y', 'Delete'].indexOf(e.key) >= 0;
      var isCmtToggle = bare && !overlay && e.key === 'c';

      // 縦スクロール素キー(j/k/d/u/Space/g/G)は「親へ転送」では効かない。スクロールするのは
      // iframe 内の文書で、親は html-frame が丁度 1 画面ぶんなので動かないからである。
      // ここで中身の scroller を直接動かして、md 表示と同じ操作感にする。
      // Space/矢印はネイティブでも動くが、j/k 等はネイティブに無いので自前で賄う。
      //
      // コメント中に行を掴めているときだけ j / k を譲る。ここでスクロールしてしまうと
      // カーソルの枠だけ置いて動かせなくなる。d / u / Space / g / G は譲らない
      // ——モードは本文の素キーを止めない方針（comment.js の blocksKeys:false）と揃える。
      if (!isCmtCursor && bare && !overlay &&
          applyScrollKey(e, doc.scrollingElement || doc.documentElement)) return;

      // ファイル移動([/])・ペインフォーカス(Tab)・ヘルプ(?)はアプリ全体の操作なので、iframe に
      // フォーカスがある時でも親へ委譲する（html 表示中でも移動とヘルプが死なない）。ただし:
      //  ・iframe 内の入力欄では素キーを奪わない（文字入力・フォーム内 Tab 移動を保つ）
      //  ・素キーの `/` は転送しない。rustdoc / MkDocs / Docusaurus など `/` を自前の検索
      //    ショートカットに使う生成 html は多く、ページ側のハンドラは先に登録されていて
      //    止められないので、転送すると「ページの検索 UI と親の検索バーが両方開く」二重
      //    状態になる。iframe 内から検索を開くのは ⌘F（ページ側と衝突しにくい）に絞る。
      // オーバーレイが開いていても渡す。[ / ] / Tab は親の表（keymap.js の bare）が
      // オーバーレイ中を弾くので、渡しても何も起きない。? は親でもオーバーレイ中に効く
      // （開いたヘルプを ? で閉じるため）ので、ここで止めると iframe からだけ閉じられなくなる。
      // 図の拡大の上にヘルプが開くのは、ヘルプの方が前面に出るので構わない。
      var isNav = bare && (k === '[' || k === ']' || e.key === 'Tab' || k === '?');
      // ⌃Tab / ⌃⇧Tab（タブの巡回）も渡す。修飾付きなので上の bare には入らない。
      // 入力欄の中でも渡す（親の表も入力欄で奪っている。文字入力の意味を持たない）。
      // 条件は keymap.js の tab-cycle 行（ctrlAnyShift）と手で揃えている。
      var isTabCycle = e.key === 'Tab' && e.ctrlKey && !e.metaKey && !e.altKey;
      // Escape は親のオーバーレイ（? で開いたヘルプ等）が開いている時と、コメントモード中
      // だけ転送する。? は iframe にフォーカスを残したまま開くので、これが無いと Esc で
      // 閉じられない。モードは画面を覆わないので `isOverlayOpen()` には数えられない
      // （`blocksKeys:false`）が、`c` を中から渡す以上、出口も渡さないと入ったきり出られない。
      // どちらでもない時は転送せず、iframe 内のページ自身の Esc 処理を邪魔しない。
      var isEsc = e.key === 'Escape' && (overlay || inMode);
      if (!isCmd && !isNav && !isTabCycle && !isTabGoto && !isEsc && !isCmtToggle && !isCmtCursor && !isCmtList) return;
      var ev = new KeyboardEvent('keydown', {
        key: e.key, code: e.code,
        metaKey: e.metaKey, ctrlKey: e.ctrlKey, shiftKey: e.shiftKey, altKey: e.altKey,
        bubbles: true, cancelable: true
      });
      document.dispatchEvent(ev);
      if (ev.defaultPrevented) e.preventDefault();
    });

    // ⌃ の keyup も親へ渡す（#54）。最近使った順は ⌃ を離した時点で順を確定するので、
    // iframe の中で離したことを親が知らないと、⌃Tab で辿った先がいつまでも確定しない。
    listen('keyup', function(e) {
      if (e.key !== 'Control') return;
      document.dispatchEvent(new KeyboardEvent('keyup', { key: 'Control', code: e.code, bubbles: true }));
    });

    // 右クリック: iframe 内では WebKit 標準メニュー（"Open Frame in New Window" 等、
    // このアプリでは機能しない項目）が出てしまう。抑止して、親のカスタムメニューを
    // iframe の位置ぶんずらした座標で開く（キー転送と同じ「親へ委譲」方針）。
    listen('contextmenu', function(e) {
      e.preventDefault();
      var rect = frame.getBoundingClientRect();
      document.dispatchEvent(new MouseEvent('contextmenu', {
        bubbles: true, cancelable: true,
        clientX: rect.left + e.clientX,
        clientY: rect.top + e.clientY
      }));
    });

    // 外部（http(s)・`mailto:` など）へのリンクは、ここで止めて Rust に開かせる（http(s) は
    // 既定のブラウザ、外部スキームは許可リストに入るものだけ受け持つアプリ）。
    // iframe の中の移動は、シェルの CSP（frame-src 'self'）が移動の判定より手前で止めるので、
    // target の無い普通のリンクは webview_delegate まで届かず、押しても何も起きない。
    // `_blank` / `_top` は届くが、ここで同じに扱う（preventDefault で移動そのものが起きないので、
    // 二重には開かない。デリゲートの判定は、ここを素通りした分の受け皿として残す）。
    listen('click', function(e) {
      var url = frameExternalLink(e, doc);
      if (!url || !window.ipc) return;
      e.preventDefault();
      window.ipc.postMessage('open-url:' + url);
    });

    if (opts && typeof opts.onLinkClick === 'function') {
      listen('click', function(e) {
        // 上で外へ渡したリンク。`//host/x.md` のような形を、親のプレビュー遷移に回さない。
        if (e.defaultPrevented) return;
        var link = clickedLink(e, doc);
        if (!link) return;
        if (opts.onLinkClick(link, doc)) e.preventDefault();
      });
    }

    try { bindNestedFrames(doc); } catch (e) {}
  }

  // scope 内の .html-frame を配線する。onload ごとに再バインドし、iframe 内遷移後も
  // ショートカット転送を効かせ続ける。要素単位でメモ化して二重登録を防ぐ。
  function wireHtmlFrames(scope, opts) {
    appHtmlFrames(scope).forEach(function(frame) {
      if (frame.__mdWired) return;
      frame.__mdWired = true;
      frame.addEventListener('load', function() { bindFrame(frame, opts); });
      // 保険: load が来ない/バインドに失敗しても、一定時間で必ず表示する
      // （opacity:0 のまま永久に空白、を防ぐ）。表示済みなら実質 no-op。
      setTimeout(function() { frame.style.opacity = '1'; }, 4000);
      // 既にロード済み（キャッシュ等）なら即バインドする。ただし挿入直後の iframe は
      // まだ初期 about:blank（readyState='complete'）のことがある。これを即バインドすると
      // 本物の文書が来る前に opacity を開け（＝ちらつき対策が無効化）、about:blank の背景を
      // 誤読して白箱を焼き付けてしまう。about:blank は除外し、本物の load を待つ。
      try {
        var d = frame.contentDocument;
        if (d && d.readyState !== 'loading' && d.URL !== 'about:blank') {
          bindFrame(frame, opts);
        }
      } catch (e) {}
    });
  }

  // ── キーボードナビ用の共有述語（keyscroll.js と folder.js が同じ判定を使う） ──
  // 別実装にするとフォーカス判定がズレて二重発火/無反応が出るため、必ずここに一本化する。

  // ── アプリの領域 ──────────────────────────────────────────────
  // サイドバーの列・タブ帯・本文・仕切り。md の本文はアプリの UI と同じ document にあるので、
  // `#preview-pane` や `.tree-item` を素で探すと、本文に同じ id・クラスの要素を書かれただけで
  // そちらを拾う。参照は本文が入る前（DOMContentLoaded）に 1 回だけ取り、以後は id で
  // 引き直さない。右クリックの対象探し（contextmenu.js）・ツリーの
  // キー操作（folder.js）・`.html` のプレビューの iframe の見分け（appHtmlFrames）が使う。
  // tree はツリー本体（#sidebar）、quickList は Quick Access の一覧。どちらも sidebarCol の中。
  // 1 枚ページ（folder-mode でない）にはどれも無いので、取らずに null のままにする
  // （取りにいくと本文の同名の要素を拾う）。
  //
  // ここ以外（folder.js・tabs.js・notify.js など）が後から id で引いているシェルの要素
  // （`#preview-pane`・`#tabbar-tabs`・`#tabbar-icons`・`#origin-band`・`#root-*`）は、
  // html.rs のシェルで本文ペインより前に置かれている。getElementById は文書順で最初の
  // 要素を返すので、本文に同じ id を書かれてもシェルの方が勝つ。本文より後ろに足す要素
  // （cornerStack の `#md-corner` など）はこの前提に乗れないので、作った参照を持っておく。
  var regions = { sidebarCol: null, tabbar: null, pane: null, resizer: null, tree: null, quickList: null };
  var regionsTaken = false;
  function captureRegions() {
    if (regionsTaken) return;
    if (!document.body || !document.body.classList.contains('folder-mode')) return;
    regionsTaken = true;
    regions.sidebarCol = document.getElementById('sidebar-col');
    regions.tabbar = document.getElementById('tabbar');
    regions.pane = document.getElementById('preview-pane');
    regions.resizer = document.getElementById('resizer');
    regions.tree = document.getElementById('sidebar');
    regions.quickList = document.getElementById('quick-access-list');
  }
  // md の `<style>` で position:fixed の透明な要素を置き、サイドバーやタブまで覆って
  // どこを押しても文書のリンクのクリックにする、を防ぐ。paint の封じ込めは固定配置の
  // 子の基準もこの箱にするので、本文の外へ出られない。インラインの !important は
  // 本文の CSS から外せない。
  // Why not captureRegions の中で済ませる: 参照を取るだけに見える所で枠の見た目を変えると、
  // 読む人が封じ込めの出どころを見落とす。
  function confinePane() {
    if (regions.pane) regions.pane.style.setProperty('contain', 'paint', 'important');
  }
  function setupRegions() {
    captureRegions();
    confinePane();
  }
  // 他のモジュールの DOMContentLoaded より先に取れるよう、common.js の評価時に登録する
  // （common.js は inline のスクリプトの先頭）。
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', setupRegions);
  } else {
    setupRegions();
  }
  // 呼ぶ側が持ち替えても、ここの参照は変わらないよう写しを返す。
  //
  // まだ取っていなければここで取る。folder.js の初期化は起動スクリプト（common.js より先に
  // 評価される）の DOMContentLoaded で走り、上の登録より先に呼ぶ。そこはまだ本文を入れる前
  // （本文は初期化の後の fetch で入る）なので、取ってよい。
  function getRegions() {
    if (!regionsTaken && document.readyState !== 'loading') setupRegions();
    return {
      sidebarCol: regions.sidebarCol, tabbar: regions.tabbar, pane: regions.pane,
      resizer: regions.resizer, tree: regions.tree, quickList: regions.quickList
    };
  }

  // サーバが作った `.html` のプレビューの iframe か。`?file=` の応答は、`.html` のときだけ
  // 本文ペインの直下に `.markdown-body.html-page` を置き、その中に iframe を 1 枚だけ入れる
  // （request.rs の render_html_iframe と respond_fragment）。md の本文も同じ包み
  // （`.markdown-body`）の中に入る。本文に余った `</div>` で包みを閉じて兄弟を作られても、
  // MdDocGuard.fill がペインの直下を包み 1 つに畳むので、本文の要素はペインの最初の子には
  // なれない。ここでも見るのはペインの最初の子の直下の iframe だけにする。
  // Why not `iframe.html-frame` で探す: 本文に同じクラスの iframe を書かれると、そこへ
  // ショートカットの転送や読み位置の預け先を配線してしまう。
  // Why not 「ペインの直下の子」で足りるとする: fill を通らずに本文がペインへ入る経路が
  // 増えたとき、2 つ目以降の子に作られた偽物まで通してしまう。
  function isAppHtmlFrame(f) {
    var page = f && f.parentElement;
    var pane = regions.pane;
    return !!(page && pane && page.parentElement === pane && pane.firstElementChild === page &&
      page.classList.contains('html-page') && page.classList.contains('markdown-body') &&
      f.tagName === 'IFRAME' && f.classList.contains('html-frame'));
  }
  // scope の中の、サーバが作った `.html` のプレビューの iframe（0 枚か 1 枚）。
  function appHtmlFrames(scope) {
    var root = scope || document;
    if (!root.querySelectorAll) return [];
    return Array.prototype.filter.call(root.querySelectorAll('iframe.html-frame'), isAppHtmlFrame);
  }

  // スクロール主体。シェルは #preview-pane、1 枚もの（md の直開き）は document。
  function getScroller() {
    return document.querySelector('#preview-pane')
      || document.scrollingElement
      || document.documentElement;
  }

  // ── 読み位置（タブ / ホットリロードが持ち回る値） ──────────────
  // html 表示だけスクロールの主体が違う。.html-frame が画面 1 枚ぶんを占めて
  // 中の文書がスクロールするので、親の #preview-pane は常に 0 のまま動かない。
  // 呼ぶ側（tabs.js の saveActiveState / folder.js の loadPreview）が md と html を
  // 場合分けせずに済むよう、「いま誰がスクロールしているか」をここへ集める。

  // いま出ている html の iframe。html 表示でなければ null。
  function htmlFrame() {
    return appHtmlFrames(regions.pane)[0] || null;
  }

  // iframe の中のスクロール要素。本物の文書がまだ来ていない（挿入直後の
  // about:blank）／ cross-origin なら null。
  function frameScroller(frame) {
    try {
      var d = frame.contentDocument;
      if (!d || d.URL === 'about:blank') return null;
      return d.scrollingElement || d.documentElement;
    } catch (e) {
      return null;
    }
  }

  // いまの読み位置。
  function readScroll() {
    var frame = htmlFrame();
    if (!frame) {
      var p = getScroller();
      return p ? p.scrollTop : 0;
    }
    // 復元待ちの値があるならそれがいまの読み位置。load 前（中身がまだ無い）と、
    // load 後 restoreFrameScroll が戻すまでの数フレームの両方をこれで覆う。
    // 素直に scrollTop を返すと、その間に別タブへ移るだけで位置が 0 に消える。
    if (frame.__mdScrollTo) return frame.__mdScrollTo;
    var sc = frameScroller(frame);
    return sc ? sc.scrollTop : 0;
  }

  // 読み位置を戻す。html は中身が load されるまで代入しても効かないので、
  // iframe へ預けて bindFrame に消費させる。差し替えの直後（hydrate の前）に呼ぶ。
  function restoreScroll(top) {
    var frame = htmlFrame();
    if (!frame) {
      var p = getScroller();
      if (p) p.scrollTop = top || 0;
      return;
    }
    frame.__mdScrollTo = top || 0;
  }

  // ピクセルの読み位置を入れ直し、本文の高さが落ち着くまで保つ。hydrate の後に呼ぶ。
  //
  // ピクセルで戻すのは「同じファイルを同じ表示で開き直す」時だけ（タブへ戻る）。
  // レイアウトが元と同じになるので、行へ丸めるより exact に戻せる。ただし入れる
  // 時点の高さはまだ暫定で、hydrate の整形と mermaid / drawio / 画像の遅延描画で
  // 後から変わる——入れっぱなしにすると、読み位置が伸びたぶんずれる（mermaid の
  // あるファイルでタブに戻ると 900px が 1439px になった）。錨と同じ扱いにする。
  //
  // hydrate より前に呼んではいけない。その hydrate 自身が bodySwaps を進めるので、
  // 追随が「次の差し替えが来た」と見て最初の通知で手を離してしまう。
  //
  // html の iframe 表示では何もしない。あちらの読み位置は中身の load 後に
  // bindFrame が入れるので、ここで触ると預けた値と二重になる。
  function holdScroll(top) {
    if (htmlFrame()) return;
    var p = getScroller();
    if (!p) return;
    var want = top || 0;
    p.scrollTop = want;
    holdWhileResizing(p, function() { p.scrollTop = want; });
  }

  // ── 行アンカー（本文の入れ替えを跨いで読み位置を保つ） ──────────
  // ピクセルの scrollTop は、中身が入れ替わると意味を失う。同じファイルでも
  // レンダリング結果とソース（⌘R）では高さが 1.6 倍ほど違うので、そのまま代入すると
  // 数十行ぶん飛ぶ。行番号（html.rs が振る data-src-line）は表示の種類が変わっても
  // 同じものを指すので、こちらを持ち回る。
  //
  // ユニットは md 側がブロック単位（段落は開始〜終了行）、ソース側が 1 行 1 個。
  // 対応付けは unitAtLine が吸収する（コメント機能が使っているのと同じ規則）。
  function unitStart(u) { return parseInt(u.dataset.srcLine, 10); }
  function unitEnd(u) {
    return u.dataset.srcEndLine ? parseInt(u.dataset.srcEndLine, 10) : unitStart(u);
  }
  // 同じ行に並んだユニットのうち何番目か（1 始まり）。改行を入れずに出力された html では
  // 1 行に見出しも段落も入るので、行番号だけでは見分けられない（#90）。サーバは 2 つ目から
  // しか data-src-nth を付けないので、無ければ 1 番目。
  // 整数として扱えない値（文書が自分で書いた 300 桁の数字など）は 1 番目とみなす。
  // Infinity が混ざると位置の比較が NaN になる。
  function unitNth(u) {
    var n = parseInt(u.dataset.srcNth, 10);
    return Number.isSafeInteger(n) && n > 1 ? n : 1;
  }

  // ── 位置（行, その行で何番目か） ──
  // 位置は { line, nth } で、行・番号の順に比べる。1 行 1 ユニットの表示（md の大半・
  // ソース表示）では番号は全部 1 なので、行だけで比べるのと同じ結果になる。
  function cmpPos(a, b) { return a.line !== b.line ? a.line - b.line : a.nth - b.nth; }
  // ユニットが占める位置の始まり。
  function unitStartPos(u) { return { line: unitStart(u), nth: unitNth(u) }; }
  // ユニットが占める位置の終わり。開きタグの位置だけで比べると、tr や blockquote のような
  // 入れ物が幅の無い点になり、段落から tr の最初のセルまで選んだだけで tr ごと（=範囲の
  // 外のセルまで）拾ってしまう。中にある最後のユニットの位置までを入れ物の幅とする。
  // 複数行にまたがるユニット（md の段落・表）は、終わりの行の中のどこまでかを持たないので
  // その行の最後までとする（中のユニットもその行までに収まる）。
  function unitEndPos(u) {
    if (unitEnd(u) !== unitStart(u)) return { line: unitEnd(u), nth: Infinity };
    var inner = u.querySelectorAll('[data-src-line]');
    if (!inner.length) return unitStartPos(u);
    var last = inner[inner.length - 1];
    return unitEnd(last) !== unitStart(last)
      ? { line: unitEnd(last), nth: Infinity }
      : unitStartPos(last);
  }

  // scope 内の全 [data-src-line] ユニットを文書順の配列で返す。呼び出し側で 1 回
  // 取得して使い回せるよう、走査結果をそのまま渡す形にしてある。
  // scope 省略時に getScroller() へ落とさないのは、渡し漏れ（null）を「ペイン全体」と
  // 読み替えてしまうと、錨れない表示でも錨れたことになるため。
  function allUnits(scope) {
    return scope ? Array.prototype.slice.call(scope.querySelectorAll('[data-src-line]')) : [];
  }

  // 行番号 → 錨ユニット。その行から始まるユニットを優先し、無ければその行を範囲に
  // 含むいちばん小さいユニットへ落とす。raw（1 行 1 ユニット）で見ていた行が、
  // プレビュー側では段落ユニットの内側にしか無い、という非対称をここで吸収する。
  // units は allUnits() の結果を使い回すための任意引数。
  //
  // 見つからない（null）は「この表示にその行は無い」で、コメント側はそれを見て
  // 印を出さない判断に使う。読み位置の復元はもう一段粘る（下の nearestUnit）。
  //
  // nth（その行で何番目か）を渡すと、同じ行に並んだユニットからそれを選ぶ。この表示に
  // その番号が無ければ（ソース表示は 1 行 1 ユニット・ファイルが書き換わった）行だけで探す。
  // 1 番目は「番号を持たないもの」から先に探す。パーサが要素を並べ替えると（表の中に
  // 書いた p が表の前へ出される）、文書順で最初の要素が 1 番目とは限らないため。
  //
  // セレクタを組み立てるのはここだけにする。line / nth は整数に限る——属性から読んだ値を
  // そのまま入れると、文書が書いた `"]` で querySelector が例外を投げ、本文の差し替え
  // （hydrate）ごと止まる。
  function unitAtLine(scope, line, units, nth) {
    if (!scope || !Number.isSafeInteger(line) || line < 1) return null;
    var sel = '[data-src-line="' + line + '"]';
    if (Number.isSafeInteger(nth) && nth > 1) {
      var nthHit = scope.querySelector(sel + '[data-src-nth="' + nth + '"]');
      if (nthHit) return nthHit;
    } else {
      var first = scope.querySelector(sel + ':not([data-src-nth])');
      if (first) return first;
    }
    var exact = scope.querySelector(sel);
    if (exact) return exact;
    var best = null, bestSpan = Infinity;
    (units || allUnits(scope)).forEach(function(u) {
      var s = unitStart(u), e = unitEnd(u);
      if (s <= line && line <= e && (e - s) < bestSpan) { best = u; bestSpan = e - s; }
    });
    return best;
  }

  // スクローラの「画面上端」の client 座標。document がスクローラのときは 0 で、
  // rect.top（= -scrollTop）を使うと二重に引いてしまう。
  function viewportTop(sc) {
    if (sc === document.scrollingElement || sc === document.documentElement || sc === document.body) return 0;
    return sc.getBoundingClientRect().top;
  }

  // ユニット内の 1 行あたりの高さ。使い道は 2 つで、どちらも「1 行が画面で占める高さ」。
  // ・複数行ユニット（段落など）を行で按分する。raw は 1 行 1 ユニットなので、
  //   按分しないと長い段落の頭まで戻される。
  // ・行内オフセットの上限。1 行しか占めないユニットでも、表示によって高さが桁で
  //   違う（ファイルリンクのコード埋め込みは md 1 行 = 数百 px、raw では 1 行 20px）。
  function unitLineHeight(u, rect) {
    var span = unitEnd(u) - unitStart(u) + 1;
    return rect.height > 0 ? rect.height / span : 0;
  }

  // そのユニットが実際に見えているか。閉じた <details> の中身はレイアウトされていて
  // 矩形も持つ（WebKit で実測。offsetParent も null にならない）ので、rect の有無では
  // 弾けない。checkVisibility が無い engine では素通しにする——錨が消えて位置が
  // 飛ぶより、少しズレる方がまし。
  function isShown(u) {
    return typeof u.checkVisibility !== 'function' || u.checkVisibility();
  }

  // いまの読み位置を行で表す。{ line, offset } の offset はその行の上端が画面上端から
  // どれだけ離れているか。錨れるユニットが無ければ null（html の iframe 表示・
  // git 差分・ソース行を包まなかった巨大ファイル）。
  //
  // 入れ子は内側を採る。<details> は生 HTML 経由なので data-src-end-line を持たず
  // （html.rs の inject_html_src_line）、本文全体を囲む「1 行のユニット」になる。
  // 文書順の最初で決めると、開いた <details> の中はどの行も錨になれない。
  function readAnchor(scroller) {
    var sc = scroller || getScroller();
    if (!sc || htmlFrame()) return null;
    var vt = viewportTop(sc);
    var units = allUnits(sc);
    var best = null, bestRect = null;
    for (var i = 0; i < units.length; i++) {
      var u = units[i];
      // 決まったユニットの外に出たら打ち切る。文書順なので後ろは必ず下にある。
      if (best && !best.contains(u)) break;
      var r = u.getBoundingClientRect();
      if (r.bottom <= vt) continue;   // 画面上端より上に抜けたユニット
      if (!isShown(u)) continue;      // 候補になった時だけ見る（走査全体では引かない）
      best = u;
      bestRect = r;
    }
    if (!best) return null;
    var lh = unitLineHeight(best, bestRect);
    var into = lh ? Math.min(unitEnd(best) - unitStart(best), Math.floor((vt - bestRect.top) / lh)) : 0;
    if (into < 0) into = 0;
    var offset = Math.round(bestRect.top + into * lh - vt);
    // 正のオフセット（錨の行が画面上端より下から始まる）は捨てる。上に空いている
    // ぶんはユニットに覆われていない領域——ブロックの余白、<hr>、生 HTML のブロック
    // （html.rs は details / summary の開きタグにしか行番号を振らない）——で、
    // 高さは表示ごとに違うので持ち回れない。「その行を上端に置く」が正しい持ち回り。
    return { line: unitStart(best) + into, offset: offset > 0 ? 0 : offset };
  }

  // 錨の行がこの表示に存在しないときの受け皿。空行・区切り線・コードフェンスの行は
  // ソース側では 1 行 1 ユニットなのに、レンダリング結果には対応する要素が無い。
  // ここで諦めるとピクセルのフォールバックへ落ち、⌘R の往復で読み位置が飛ぶ
  // （見出し直前の空行から戻ると、中見出しの手前まで巻き戻されていた）。
  //
  // 読む向き（下）にいちばん近いユニットへ寄せる。行そのものが無いので行内の
  // オフセットは意味を持たない——頭を画面上端に合わせる。後ろに何も無ければ
  // 最後のユニットの末尾行へ落とす（末尾の空行から戻る場合）。
  function nearestUnit(units, line) {
    for (var i = 0; i < units.length; i++) {
      if (unitStart(units[i]) >= line && isShown(units[i])) {
        return { el: units[i], line: unitStart(units[i]) };
      }
    }
    for (var j = units.length - 1; j >= 0; j--) {
      if (isShown(units[j])) return { el: units[j], line: unitEnd(units[j]) };
    }
    return null;
  }

  // 錨へ寄せる。寄せられるユニットが無ければ false（呼び出し側がピクセルへ落ちる）。
  function applyAnchor(a, sc) {
    var units = allUnits(sc);
    var u = unitAtLine(sc, a.line, units);
    var line = a.line, offset = a.offset;
    // 見えていないユニット（閉じた <details> の中身）へ寄せても画面は動かない。
    if (u && !isShown(u)) u = null;
    if (!u) {
      var near = nearestUnit(units, a.line);
      if (!near) return false;
      u = near.el;
      line = near.line;
      offset = 0;
    }
    var vt = viewportTop(sc);
    var r = u.getBoundingClientRect();
    var lh = unitLineHeight(u, r);
    // オフセットは「その行をどれだけ読み進めたか」なので (-lh, 0] に収まる。負側を
    // 放すと、md で背の高い埋め込み（1 行 = 数百 px）の中ほどから ⌘R したときに
    // raw の 20px の行へ数百 px が乗って十数行ぶん下へ抜ける。正側は readAnchor が
    // 既に落としているが、錨は外から来る値なのでここでも閉じておく。
    if (offset < -lh) offset = -lh;
    else if (offset > 0) offset = 0;
    var lineTop = r.top + (line - unitStart(u)) * lh;
    sc.scrollTop += Math.round(lineTop - vt - offset);
    return true;
  }

  // いま張っている追随の手を離す関数（張っていなければ null）。読み位置の持ち主は
  // 常に 1 つなので、新しく張る時は前のを畳む。
  var holdRelease = null;

  // 読み位置を意図的に動かす側（コメントのジャンプなど）が、追随に手を離させる。
  // scrollIntoView は wheel も pointerdown も keydown も出さないので、下の解放条件
  // では気づけない——気づけないまま高さが変わると、飛んだ先から引き戻してしまう。
  function dropScrollHold() {
    if (holdRelease) holdRelease();
  }

  // この keydown が表示の切り替え（⌘R / ⌘D）か。判定は keymap の表に聞く。ここで
  // 修飾キーを自前で見ると、割り当てが変わったときに静かに食い違う。
  function isViewToggleKey(e) {
    var binds = (window.MdKeymap && MdKeymap.binds) || [];
    for (var i = 0; i < binds.length; i++) {
      var b = binds[i];
      if (!b.run || b.run.indexOf('view-') !== 0 || !b.match) continue;
      if (b.match(e) && (!b.when || b.when(e))) return true;
    }
    return false;
  }

  // 修飾キー自身の keydown。⌘R は Meta → r の 2 発来るので、1 発目で手を離すと
  // 表示の切り替えを見分ける前に解放してしまう。
  function isModifierKey(e) {
    return e.key === 'Meta' || e.key === 'Control' || e.key === 'Shift' ||
           e.key === 'Alt' || e.key === 'CapsLock';
  }

  // 本文の高さが落ち着くまで、読み位置を入れ直し続ける。
  //
  // 差し替え直後の高さは暫定値。mermaid / drawio は lib のロードと描画まで、画像は
  // load まで実寸を持たない（sample.md では hydrate 直後の 2 つの mermaid が 184+162px
  // で、描画後に 339+519px ——読んでいる場所の上で 512px 伸びる）。上でこれが起きると、
  // 伸びたぶんそのまま読み位置が抜ける。⌘R を往復するたびに少しずつ上がって、
  // 読み位置が mermaid 自身に届いたところで止まる、という形で出た。
  //
  // WebKit の scroll anchoring が補ってくれることもあるが、当てにしない
  // （Playwright の WebKit では補われ、実機では抜けた）。apply はその時点の実測から
  // 入れ直すだけなので、エンジンが既に補っていれば no-op になる。
  //
  // 手を離すのは 4 つ。ユーザーが読み進めた（wheel / ドラッグ / キー）・別の誰かが
  // 読み位置を動かした（dropScrollHold）・次の差し替えが来た・時間切れ。
  // キーのうち「表示の切り替え」だけは離さない——⌘R の連打が自分の直前の追随を
  // 止めてしまい、未描画のまま次の錨を読んでズレが積もる。
  var HOLD_MS = 1500;

  function holdWhileResizing(sc, apply) {
    dropScrollHold();
    if (typeof ResizeObserver === 'undefined') return;
    var gen = bodySwaps;
    function onKey(e) {
      if (isModifierKey(e) || isViewToggleKey(e)) return;
      release();
    }
    function release() {
      if (holdRelease === release) holdRelease = null;
      ro.disconnect();
      clearTimeout(timer);
      window.removeEventListener('wheel', release, true);
      window.removeEventListener('pointerdown', release, true);
      window.removeEventListener('keydown', onKey, true);
    }
    var ro = new ResizeObserver(function() {
      if (gen !== bodySwaps) { release(); return; }  // 次の差し替えが自分の読み位置を持っている
      apply();
    });
    var timer = setTimeout(release, HOLD_MS);
    window.addEventListener('wheel', release, true);
    window.addEventListener('pointerdown', release, true);
    window.addEventListener('keydown', onKey, true);
    holdRelease = release;
    // document がスクローラのときの本文は body。firstElementChild は <head> になる。
    ro.observe(sc === document.scrollingElement || sc === document.documentElement
      ? document.body : (sc.firstElementChild || sc));
  }

  // 錨へ寄せ、本文の高さが落ち着くまで寄せ直す。
  function restoreAnchor(a, scroller) {
    var sc = scroller || getScroller();
    if (!a || !sc) return false;
    if (!applyAnchor(a, sc)) return false;
    holdWhileResizing(sc, function() { applyAnchor(a, sc); });
    return true;
  }

  // ファイルツリー（サイドバー）にフォーカスがあるか。ツリー操作の起点判定。
  // 本文に `id="sidebar"` を書かれても拾わないよう、起動時に取ったツリーの参照で見る。
  function isSidebarFocused() {
    var s = regions.tree;
    return !!(s && s.contains(document.activeElement));
  }

  // ── オーバーレイのレジストリ ──────────────────────────────────
  // 検索バー・ヘルプ・ファイル検索・右クリックメニュー・コメント入力は、互いに
  // 2 点だけ気にする必要がある:
  //   (1) 開いている間は本文の素キー（j/k・c・/ など）を止める
  //   (2) Esc は「いちばん前にある 1 つ」だけを閉じる
  //
  // 以前は (1) の判定が id のハードコード列で、(2) は各モジュールが自前で Esc を拾い
  // 「他が開いていたら譲る」を個別に書いていた。6 つ目を足すには 3 箇所を揃える必要が
  // あり、譲り合いの条件も書き写すたびにズレる形だった。ここに登録制で集約する。
  //
  // spec: {
  //   id, isOpen(), close(),
  //   priority   … 大きいほど前面。Esc はこれが最大の 1 つだけを閉じる
  //   blocksKeys … 開いている間、本文の素キーを止めるか（既定 true）
  //   keepOnOpen … 外から画面の中身が差し替わるとき（closeOverlays）に残すか（既定 false）
  // }
  //
  // Why not keepOnOpen を blocksKeys で兼ねる: 別の命題だから。前者は「素キーを
  // 止めるか」＝入力の話、後者は「外から本文が差し替わるときに残すか」＝作業の話。
  // 実際いま母集団が違う（`keepOnOpen` は ⌘P・コメントの入力欄・コメントモードの 3 つ、
  // `blocksKeys: false` はコメントモードだけ）。
  var overlays = [];

  function registerOverlay(spec) {
    overlays.push(spec);
    overlays.sort(function(a, b) { return b.priority - a.priority; });
  }

  // 開いているオーバーレイを前面順に返す。exceptId はその 1 つを除く。
  function openOverlays(exceptId) {
    return overlays.filter(function(o) {
      if (o.id === exceptId) return false;
      try { return !!o.isOpen(); } catch (e) { return false; }
    });
  }

  // 画面を覆っているオーバーレイをまとめて畳む。ユーザーの操作ではなく、外から本文が
  // 差し替わるとき（#31 の転送）に使う——各オーバーレイの「自分で閉じる」経路が走らない
  // ので、残すと別のファイルの上に前のファイル向けのものが居残る。
  // close() が投げても列が途中で止まらないよう 1 つずつ包む（openOverlays は絞り込んだ
  // 新しい配列を返すので、閉じながら回しても元の登録順は壊れない）。
  // 閉じる順は前面から（openOverlays が priority 降順で返す）。いま掃く 3 つ
  // （ヘルプ・右クリックメニュー・検索バー）は互いのフォーカスを触らないので、
  // 順序に依存は無い。前面からにしてあるのは Esc（最前面の 1 つだけ閉じる）と
  // 揃えるためで、掃く対象が増えたときに「開く前のフォーカスへ戻す」ものが入ると
  // 順序が効き出す——そのときここを測るテストを足すこと。
  function closeOverlays() {
    openOverlays().forEach(function(o) {
      if (o.keepOnOpen) return;
      try { o.close(); } catch (e) {}
    });
  }

  // 素キーを止めるべきオーバーレイが開いているか。毎 keydown（巨大ファイルでの j/k
  // 連打を含む）で走るので、各 isOpen() は getElementById か class 参照だけで済ませる
  // （querySelector による document 全走査は使わない。各オーバーレイに安定 id がある）。
  function isOverlayOpen(exceptId) {
    return openOverlays(exceptId).some(function(o) { return o.blocksKeys !== false; });
  }

  // Esc を 1 箇所で受ける。最前面の 1 つだけ閉じてそこで止めるので、1 回の Esc で
  // 2 つ閉じることも、誰も閉じないこともない。capture で各モジュールより先に受ける。
  document.addEventListener('keydown', function(e) {
    if (e.key !== 'Escape') return;
    var open = openOverlays();
    if (!open.length) return;
    e.preventDefault();
    e.stopPropagation();
    open[0].close();
  }, true);

  // ── クリップボードとトースト ──────────────────────────────────
  // クリップボードへ入れる前に落とす、見えない制御の文字。双方向の制御（文字の並びを
  // 見た目と入れ替える）・ゼロ幅の文字・制御文字・タグ文字は、貼った先で別の意味になり
  // うるのに画面では見えない。タブ・改行・改ページは残す。ゼロ幅接合子
  // （U+200C / U+200D）は絵文字の並びやペルシア語・インド系の文字の一部なので残す。
  // タグ文字のうち、黒旗（U+1F3F4）に続いて終わりの印（U+E007F）で閉じる並びは
  // イングランド・スコットランド・ウェールズの旗の絵文字なので、並びごと残す。
  // 双方向の制御のうち、向きの印（LRM / RLM / ALM。U+200E・U+200F・U+061C）は残す。
  // アラビア語・ヘブライ語の文で数字や記号の並びを正しく見せるのに普通に使われ、落とすと
  // 貼った先で並びが崩れる。並びを入れ替えられるのは埋め込み・上書き・分離の制御
  // （U+202A〜202E・U+2066〜2069）の方なので、そちらは落とす。
  var INVISIBLE_CHARS = /(\u{1F3F4}[\u{E0020}-\u{E007E}]+\u{E007F})|[\u0000-\u0008\u000B\u000E-\u001F\u007F-\u009F\u200B\u202A-\u202E\u2060-\u2064\u2066-\u206F\uFEFF\u{E0000}-\u{E007F}]/gu;
  // 改行は LF に揃える。CR だけの改行は、画面では改行に見えないのに貼った先では改行に
  // なることがあり、見せたものと写したものが食い違う。
  function cleanCopyText(text) {
    return String(text || '').replace(/\r\n?/g, '\n')
      .replace(INVISIBLE_CHARS, function(m, flag) { return flag || ''; });
  }

  // 書き込み口はここ 1 つに寄せる（コードブロックの Copy・右クリックの「コピー」・
  // コメントの全部コピー・選択即コピーが全部ここを通る）。
  //
  // navigator.clipboard を先に試し、駄目なら Rust（NSPasteboard）へ回す。
  // 以前は隠し textarea + execCommand で代替していたが、あれは textarea を select()
  // するのでユーザーの選択範囲をその場で壊す——選択即コピーでは致命的なので捨てた。
  //
  // mdpreview:// は実測で secure context 扱いになり navigator.clipboard も生えている。
  // 落ちるのは「ユーザー ジェスチャの外から呼ぶと NotAllowedError で reject」の方で、
  // IPC はその受け皿。死にコードではなく、ジェスチャの無いコピーが必ず通る道である。
  // IPC は投げっぱなしなので、その経路の done() は成功の確認ではなく送信の確認。
  //
  // 見えない制御の文字はここで落とす。書き込み口が 1 つなので、どの経路のコピーも漏れない。
  // done には実際に入れた文字列を渡す。落とした結果が
  // 空なら fail('empty')。
  function copyText(text, done, fail) {
    text = cleanCopyText(text);
    if (!text) { if (fail) fail('empty'); return; }
    var viaIpc = function() {
      // wry は IPC の本文を CStr で読むので、NUL を含む文字列はそこで黙って切れる。
      // NUL は上の cleanCopyText で落ちるので普段はここに来ないが、落とす文字の表を
      // 変えたときに一部だけ入れて成功と言わないよう、失敗として返す守りは残す。
      if (!window.ipc || text.indexOf('\u0000') >= 0) { if (fail) fail(); return; }
      window.ipc.postMessage('copy:' + text);
      if (done) done(text);
    };
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(function() { if (done) done(text); }).catch(viaIpc);
    } else {
      viaIpc();
    }
  }

  // 選択中のテキスト（前後の空白だけなら空文字）。
  // .html-frame の中の選択は親の getSelection に出てこないので、親が空なら
  // iframe の文書も見る。doc を渡せばその文書だけを見る。
  //
  // フレームを覗くときは hasFocus() で「いま操作しているフレーム」に絞る。WebKit は
  // フォーカスが外れても選択を保持するので、これが無いと html を見た後に別の場所を
  // 右クリックした時、ずっと前の選択を拾って「選んでいないテキスト」をコピーする。
  // search.js の selectedText が同じ理由で同じガードを持つ。
  function selectionText(doc) {
    var pick = function(d) {
      try {
        var s = d && d.getSelection ? String(d.getSelection()) : '';
        return s && s.trim() ? s : '';
      } catch (e) { return ''; }
    };
    if (doc) return pick(doc);
    var own = pick(document);
    if (own) return own;
    var frames = appHtmlFrames(regions.pane);
    for (var i = 0; i < frames.length; i++) {
      var fd;
      try { fd = frames[i].contentDocument; } catch (e) { continue; } // 外部遷移で cross-origin
      if (!fd || !fd.hasFocus()) continue;
      var got = pick(fd);
      if (got) return got;
    }
    return '';
  }

  // ── 選択範囲をマークダウンのソース寄りに直す ────────────────────
  // レンダリング結果をなぞると、ブラウザが返すのは「見えている文字」なので記法が全部
  // 落ちる。`コード` を選んでもバッククォートが付かず、貼った先で地の文に化ける。
  //
  // 戻すのはコードの記法だけ（バッククォートとフェンス）。太字やリンクまで戻すと、
  // 文章をチャットへ貼るときに記号が邪魔になる方が多い。
  //
  // 作り方は「選択範囲の複製を画面外へ写し、そこで code を書き換えて innerText を読む」。
  // 段落・行・表の切れ目をどう文字にするかはブラウザに任せられるので、空白と改行の畳み方が
  // 素のコピーと揃う。自前で走査すると、表のタブ区切りや <br> や white-space の扱いを
  // ひとつずつ再現する話になる。
  var MIRROR_MAX = 200000;   // 写しを作るのを諦める選択の長さ（巨大ファイルの全選択対策）

  function elOf(node) {
    return node && (node.nodeType === 1 ? node : node.parentElement);
  }

  // 中身を ` で包むための区切り。中の最長の連続バッククォートより 1 本長くする。
  function ticksFor(text, min) {
    var run = 0, max = 0;
    for (var i = 0; i < text.length; i++) {
      if (text.charAt(i) === '`') { run++; if (run > max) max = run; } else run = 0;
    }
    var out = '';
    while (out.length < Math.max(min, max + 1)) out += '`';
    return out;
  }

  // インラインコード。CommonMark は両端の空白 1 文字を剥がすので、端が ` か空白のときは
  // 空白で詰めておく（詰めないと `` `x`` のように区切りと中身が繋がって読めなくなる）。
  function inlineCode(text) {
    var pad = (/^`|`$/.test(text) || (/^\s/.test(text) && /\s$/.test(text))) ? ' ' : '';
    var fence = ticksFor(text, 1);
    return fence + pad + text + pad + fence;
  }

  // コードブロック。info は fence の情報文字列（`rust` や `sh:install.sh`）。
  function fencedCode(text, info) {
    var fence = ticksFor(text, 3);
    return fence + info + '\n' + text.replace(/\n+$/, '') + '\n' + fence;
  }

  // fence の情報文字列。原文どおりの値は Rust が .code-wrapper の data-fence に置く
  // （html.rs の fence_attr）。写しが wrapper を含まない場合の保険として、hljs が
  // 混ぜた class から言語だけ拾う（先に来るのが原文の言語で、後ろは hljs の検出結果）。
  function fenceInfo(code) {
    var wrap = code.closest ? code.closest('.code-wrapper') : null;
    var info = wrap && wrap.getAttribute('data-fence');
    if (info) return info;
    var m = /(?:^|\s)language-(\S+)/.exec(code.className || '');
    // hljs は言語を判定できなかったブロックに language-undefined を付ける（indented な
    // コードブロックがこれになる）。原文の情報ではないので情報無しの fence として扱う。
    return m && m[1] !== 'undefined' ? m[1] : '';
  }

  function hasCode(body, range) {
    var codes = body.querySelectorAll('code');
    for (var i = 0; i < codes.length; i++) {
      // intersectsNode が無い/投げる環境では写しの側で判断させる（多く付くより
      // 落ちる方が困る）。
      try { if (range.intersectsNode(codes[i])) return true; } catch (e) { return true; }
    }
    return false;
  }

  // 選択の中の要素のうち、画面に文字が出ていないもの（寸法 0・切り抜く箱の外）。
  // 本文の CSS で `font-size:0` や `position:absolute; left:-9999px` にした文字は、目では
  // 選んでいないのに選択の文字列には入る。AI が書いた md に見えない指示を仕込まれると、
  // 選択即コピーでそれがチャットへ貼られる。
  //
  // 返すのは、range.cloneContents() が作る複製の要素と同じ順（文書順）に並べた真偽値。
  // 複製は「範囲に掛かる要素」を文書順に 1 つずつ写すので、元の要素を同じ順に集めれば
  // 添字で対応が取れる（数が合わないときは呼ぶ側が使わない）。
  //
  // 見ないもの: 透明・文字色・clip-path・小さな overflow の箱で一部だけ隠したもの。どれも
  // 見た目の判定で、取り違えると読めている文字をコピーから落とす。
  // `firstOnly` なら、最初の見えない要素で止めてその 1 つだけを返す（有無を知りたいだけの
  // ときに、範囲の要素を全部歩かない）。歩く要素の数には上限を置き、超えたら「見えない文字
  // あり」側（`[true]`）へ倒す（写さない方へ倒れるだけで、何も漏れない）。
  var HIDDEN_WALK_MAX = 50000;
  function hiddenFlags(body, range, firstOnly) {
    var anc = elOf(range.commonAncestorContainer);
    if (!anc) return [];
    var ctx = newHiddenCtx();
    var out = [];
    var broken = false;
    // 範囲に掛からない要素は、その子孫も掛からないので枝ごと飛ばす（選択が 2 段落にまたがる
    // だけで共通祖先が本文全体になるので、全部を歩くと重い）。
    var walker = document.createTreeWalker(anc, NodeFilter.SHOW_ELEMENT, {
      acceptNode: function(n) {
        try { return range.intersectsNode(n) ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT; }
        catch (e) { broken = true; return NodeFilter.FILTER_REJECT; }
      }
    });
    // 共通祖先そのものは複製に入らない（中身だけが写る）ので、子孫から数える。共通祖先と
    // その上は hiddenAncestor が別に見る。
    var seen = 0;
    for (var el = walker.nextNode(); el; el = walker.nextNode()) {
      if (firstOnly && ++seen > HIDDEN_WALK_MAX) return [true];
      var hidden = isHiddenText(el, ctx);
      if (firstOnly && hidden) return [true];
      out.push(hidden);
    }
    return broken ? [] : out;
  }

  // 1 回の判定の中で使い回す、要素ごとの「切り抜く箱」の覚え。
  function newHiddenCtx() {
    return { clip: new Map() };
  }

  // el の文字を描ける範囲（ビューポート座標）。いちばん近い、中身を切り抜く祖先の箱で測る。
  // スクロールする向きはスクロールで届く全長（横に長い表・コードの行の、スクロールで
  // 隠れている側は読める）、`overflow:hidden` / `contain:paint` の向きは箱そのもの。
  // 切り抜く祖先が無ければ文書全体（スクロールで届く範囲）。
  // Why not 本文（.markdown-body）の箱で測る: `overflow:auto` の表やコードブロックの中で
  // 横へはみ出した文字が本文の箱の外になり、読めるのにコピーから落ちる。
  // Why not 切り抜く祖先をすべて重ねる: 絶対配置の要素は包含ブロックでない祖先の
  // overflow をすり抜けるので、祖先を増やすほど見えている文字を落とす側へ倒れる。近い 1 つで
  // 止め、その取りこぼし（すり抜けた先がさらに外の箱で切られているもの）は諦める。
  function clipBox(ctx, el) {
    if (!el || el === document.documentElement) {
      var se = document.scrollingElement || document.documentElement;
      var x0 = -(window.scrollX || 0), y0 = -(window.scrollY || 0);
      return { left: x0, top: y0, right: x0 + se.scrollWidth, bottom: y0 + se.scrollHeight };
    }
    if (ctx.clip.has(el)) return ctx.clip.get(el);
    var cs = getComputedStyle(el);
    var paint = /\b(paint|strict|content)\b/.test(cs.contain || '');
    var box;
    if (cs.overflowX === 'visible' && cs.overflowY === 'visible' && !paint) {
      box = clipBox(ctx, el.parentElement);
    } else {
      var r = el.getBoundingClientRect();
      var scrollsX = cs.overflowX === 'auto' || cs.overflowX === 'scroll';
      var scrollsY = cs.overflowY === 'auto' || cs.overflowY === 'scroll';
      var sx = r.left + el.clientLeft - el.scrollLeft, sy = r.top + el.clientTop - el.scrollTop;
      box = {
        left: scrollsX ? sx : r.left,
        right: scrollsX ? sx + el.scrollWidth : r.right,
        top: scrollsY ? sy : r.top,
        bottom: scrollsY ? sy + el.scrollHeight : r.bottom
      };
    }
    ctx.clip.set(el, box);
    return box;
  }

  function isHiddenText(el, ctx) {
    var tag = el.tagName;
    if (tag === 'BR' || tag === 'WBR') return false;
    // 寸法を先に見る（レイアウトは 1 回で済み、ほとんどの要素はここで抜ける）。
    var r = el.getBoundingClientRect();
    var noWidth = r.width < 1, noHeight = r.height < 1;
    // 切り抜く箱（clipBox）と重ならない。本文ペインは contain:paint なので、どの祖先も
    // 切り抜かなくても、ペインの外へ追い出した文字は描かれない。
    var c = clipBox(ctx, el.parentElement);
    var outside = r.right <= c.left || r.left >= c.right || r.bottom <= c.top || r.top >= c.bottom;
    if (!noWidth && !noHeight && !outside) return false;
    if (!/\S/.test(el.textContent || '')) return false;
    var cs = getComputedStyle(el);
    // display:contents は箱を作らない（寸法 0 だが、子は見えている）。display:none は
    // 選択の文字列にも innerText にも入らないので、ここで外さなくてよい。
    if (cs.display === 'contents' || cs.display === 'none') return false;
    if (noWidth && noHeight) return true;
    // 片方だけ 0 の箱は、はみ出しが見えていれば中身が出ている（`height:0` に文字を入れた段落）。
    var clips = cs.overflowX !== 'visible' || cs.overflowY !== 'visible';
    if ((noWidth || noHeight) && clips) return true;
    return outside;
  }

  // 選択の共通祖先か、その上（本文まで）が画面に出ていないか。そうなら選択の中身はすべて
  // 見えていない（`font-size:0` の span の中だけを選んだとき、共通祖先はその span になり、
  // hiddenFlags の数える子孫には入らない）。
  function hiddenAncestor(body, el) {
    var ctx = newHiddenCtx();
    for (; el && el !== body; el = el.parentElement) {
      if (el.nodeType === 1 && isHiddenText(el, ctx)) return true;
    }
    return false;
  }

  // 選択の中に、画面に出ていない文字があるか（選択即コピーが写しを作るかの判断に使う）。
  function hasHiddenText(body, range) {
    var flags = hiddenFlags(body, range, true);
    for (var i = 0; i < flags.length; i++) if (flags[i]) return true;
    return false;
  }

  function mirrorMarkdown(body, range) {
    var box = document.createElement('div');
    // 本文と同じ CSS（pre の white-space、リスト・表の箱）を継承させるため
    // .markdown-body の中へ入れる。幅も本文と揃える。
    box.style.cssText = 'position:fixed;left:-99999px;top:0;width:' + body.clientWidth + 'px;';
    box.setAttribute('aria-hidden', 'true');
    try {
      var hidden = hiddenFlags(body, range);
      box.appendChild(range.cloneContents());
      // 画面に文字が出ていない要素（hiddenFlags）。元と複製の数が合わなければ対応が
      // 取れないので、外さずに進める（多く写す方へ倒す。外し違えると読めている文字が消える）。
      var copies = box.querySelectorAll('*');
      if (copies.length === hidden.length) {
        for (var h = 0; h < copies.length; h++) {
          if (hidden[h] && copies[h].parentNode) copies[h].parentNode.removeChild(copies[h]);
        }
      }
      // 本文ではないもの。Copy ボタンは user-select:none を持たないので、素のコピーだと
      // コードブロックの末尾に "Copy" の 4 文字が混ざる。
      box.querySelectorAll(NOT_BODY_TEXT).forEach(function(n) { n.remove(); });
      // 画像・動画・draw.io の図は文字を持たない。写しに残すと、読み込みが走り直す分と
      // レイアウトの分だけ損をする。mermaid の svg はラベルが文字なので残す（素のコピーで
      // 入っていたものを、写しを経由したせいで落とさない）。
      box.querySelectorAll('img, canvas, video, audio, iframe, .mxgraph')
        .forEach(function(n) { n.remove(); });
      box.querySelectorAll('code').forEach(function(code) {
        if (!code.closest('pre')) {
          code.textContent = inlineCode(code.textContent);
          return;
        }
        // ファイル名バーは 1 行として混ざる。fence の情報文字列が同じ名前を持つので捨てる。
        var wrap = code.closest('.code-wrapper');
        var fname = wrap && wrap.querySelector('.code-filename');
        var info = fenceInfo(code);
        if (fname) fname.remove();
        // 前後を 1 行空ける。写しの innerText はブロックの境目に改行 1 つしか置かないので、
        // フェンスが前の段落や次のフェンスと地続きになる（下の \n{3,} で 1 行に詰まる）。
        code.textContent = '\n' + fencedCode(code.textContent, info) + '\n';
      });
      body.appendChild(box);
      var text = box.innerText;
      // ブロックの境目に開いた空行を 1 つに詰め、前後の余りは落とす（フェンスの前後に
      // 足した改行も、写しのマージン由来の空行もここで揃う）。
      return text ? text.replace(/\n{3,}/g, '\n\n').replace(/^\s+|\s+$/g, '') : '';
    } catch (e) {
      return '';
    } finally {
      if (box.parentNode) box.parentNode.removeChild(box);
    }
  }

  // doc は選択を持つ文書（selectionText と同じ引数）。マークダウン本文の選択でだけ
  // 記法を戻し、それ以外は selectionText と同じ文字列をそのまま返す。
  function selectionMarkdown(doc) {
    var plain = selectionText(doc);
    if (!plain) return '';
    // .html-frame の中は素の html。<code> はマークダウン由来ではないので触らない。
    if (doc && doc !== document) return plain;

    var sel, range;
    try {
      sel = document.getSelection ? document.getSelection() : null;
      range = sel && sel.rangeCount ? sel.getRangeAt(0) : null;
    } catch (e) { return plain; }
    if (!range) return plain;

    var host = elOf(range.commonAncestorContainer);
    if (!host || !host.closest) return plain;
    var body = host.closest('.markdown-body');
    // raw / diff 表示（.source-view）は既に原文そのもの。フェンスを足すと二重になる。
    if (!body || host.closest('.source-view')) return plain;
    // 見えない箱の中だけを選んでいた。
    if (hiddenAncestor(body, host)) return '';

    // 選択が 1 つの code の内側に収まっているとき。複製すると code 要素ごと範囲の外へ
    // 落ちて（部分選択の共通祖先はテキストノード）言語も分からなくなるので、素の
    // テキストをここで包む。
    var code = host.closest('code');
    if (code) {
      return code.closest('pre') ? fencedCode(plain, fenceInfo(code)) : inlineCode(plain);
    }

    // コードも見えない文字も混ざらない選択（＝普通の文章）は写しを作らずに返す。ここが大半の
    // 道で、写しを作らないぶん軽い。見えない文字が混ざるときは、写しの側で外す。
    // 見えない文字の有無は、写しを諦める長さでも先に見る（要素の寸法を読むだけで、写しの
    // ように複製と描画はしない）。諦める長さを超えていて見えない文字が混ざるなら、素の文字列を
    // 返すと外すはずの文字が写るので、空を返す（呼ぶ側は「写すものが無い」として扱う）。
    var hidden = hasHiddenText(body, range);
    if (plain.length > MIRROR_MAX) return hidden ? '' : plain;
    if (!hasCode(body, range) && !hidden) return plain;
    // 写しが空になるのは、見えている文字が無かったときと写しの組み立てに失敗したとき。
    // 見えない文字が混ざっていたなら、どちらでも空を返す（素の文字列へ戻すと、外した文字が
    // 戻ってくる）。呼ぶ側は空を「写すものが無い」として扱い、素の文字列で埋めない。
    return mirrorMarkdown(body, range) || (hidden ? '' : plain);
  }

  // 短いフィードバックの浮遊トースト（操作の結果をボタン無しで返す）。
  // 画面下中央に 1 つだけ作り、以降は文言を差し替えて使い回す。
  var toastEl = null, toastTimer = null;
  function toast(msg) {
    if (!toastEl) {
      toastEl = document.createElement('div');
      toastEl.className = 'md-toast';
      // スクリーンリーダーにも結果（コピー/削除/巡回位置）を伝える。
      toastEl.setAttribute('role', 'status');
      toastEl.setAttribute('aria-live', 'polite');
      document.body.appendChild(toastEl);
    }
    toastEl.textContent = msg;
    toastEl.classList.add('show');
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(function() { if (toastEl) toastEl.classList.remove('show'); }, 1500);
  }

  // フォーカスが文字入力欄（素キーを横取りしてはいけない要素）に乗っているか。
  // iframe 転送・スクロール素キー・フォーカス移譲の各所で同じ判定を使うため一本化する。
  function isFieldEl(el) {
    return !!(el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.isContentEditable));
  }

  // 右下フロートの共有スタック。diff / raw トグルとコメントパネル/ピルを 1 つの
  // flex コンテナに入れ、どれが在っても下から詰めて並ぶ（片方だけの時に隙間が出ない）。
  // 並び順は各要素の CSS `order` で決める（DOM 追加順に依存しない）。
  //
  // 作った要素を持っておき、id では引き直さない。スタックは body の末尾（本文ペインより後ろ）に
  // 足すので、本文に `id="md-corner"` を書かれると getElementById は文書順で先に来るそちらを返す。
  var cornerEl = null;
  function cornerStack() {
    if (!cornerEl) {
      cornerEl = document.createElement('div');
      cornerEl.id = 'md-corner';
      document.body.appendChild(cornerEl);
    }
    return cornerEl;
  }

  // 本文スクロールの素キー（vim/less 流）を、渡された scroller 1 つに適用する。
  // 親 document（keyscroll.js）と html iframe の中身（bindFrame）の両方から呼ぶ。
  // 別実装にすると同じキーで挙動がズレるので、必ずここに一本化する。
  // 処理したら preventDefault して true、未対応キーなら何もせず false を返す。
  function applyScrollKey(e, sc) {
    if (!sc) return false;
    // ⌘/Ctrl/Alt 併用は既存ショートカット等に委ねる（Shift は Space/G で使うので許可）。
    if (e.metaKey || e.ctrlKey || e.altKey) return false;
    var LINE = 40; // 1 行ぶんのスクロール量(px)
    var page = sc.clientHeight || 600;
    switch (e.key) {
      case 'j': sc.scrollTop += LINE; break;
      case 'k': sc.scrollTop -= LINE; break;
      case 'd': sc.scrollTop += page / 2; break;
      case 'u': sc.scrollTop -= page / 2; break;
      // 1 ページ送りは 0.9 ページぶん。1 割を残して直前の文脈を画面に留め、読み位置を見失わせない。
      case ' ': sc.scrollTop += (e.shiftKey ? -1 : 1) * page * 0.9; break;
      case 'g': sc.scrollTop = 0; break;
      case 'G': sc.scrollTop = sc.scrollHeight; break; // 末尾へ（clampで下端に収まる）
      default: return false;
    }
    e.preventDefault();
    return true;
  }

  // フォーカスが入力・操作系（Space/Enter で反応する要素）に乗っているか。素キーはそちらへ委ねる。
  function isInteractiveFocus() {
    var el = document.activeElement;
    if (!el) return false;
    if (isFieldEl(el)) return true;
    if (el.tagName === 'BUTTON') return true;
    if (el.tagName === 'A' && el.hasAttribute('href')) return true;
    return false;
  }

  // アプリ全体のキー。keymap.js は common.js の直後に評価されるので、ここで差し込める。
  if (window.MdKeymap) {
    MdKeymap.on('select-body', selectBody);
    MdKeymap.on('window-close', closeWindow);
  }

  window.MdCommon = {
    loadLib: loadLib,
    slugify: slugify,
    ensureHeadingId: ensureHeadingId,
    ensureHeadingIds: ensureHeadingIds,
    addCopyButtons: addCopyButtons,
    addLineNumbers: addLineNumbers,
    highlightIn: highlightIn,
    wrapSourceLines: wrapSourceLines,
    syncSrcGutter: syncSrcGutter,
    srcGutterCell: srcGutterCell,
    hydrate: hydrate,
    bodyGen: function() { return bodySwaps; },
    runMermaid: runMermaid,
    runDrawio: runDrawio,
    wireHtmlFrames: wireHtmlFrames,
    htmlFrame: htmlFrame,
    appHtmlFrames: appHtmlFrames,
    getScroller: getScroller,
    regions: getRegions,
    readScroll: readScroll,
    restoreScroll: restoreScroll,
    holdScroll: holdScroll,
    readAnchor: readAnchor,
    restoreAnchor: restoreAnchor,
    dropScrollHold: dropScrollHold,
    unitStart: unitStart,
    unitEnd: unitEnd,
    unitNth: unitNth,
    cmpPos: cmpPos,
    unitStartPos: unitStartPos,
    unitEndPos: unitEndPos,
    allUnits: allUnits,
    unitAtLine: unitAtLine,
    isSidebarFocused: isSidebarFocused,
    isOverlayOpen: isOverlayOpen,
    closeOverlays: closeOverlays,
    registerOverlay: registerOverlay,
    isInteractiveFocus: isInteractiveFocus,
    isFieldEl: isFieldEl,
    copyText: copyText,
    NOT_BODY_TEXT: NOT_BODY_TEXT,
    selectionText: selectionText,
    selectionMarkdown: selectionMarkdown,
    toast: toast,
    applyScrollKey: applyScrollKey,
    scrollToAnchor: scrollToAnchor,
    clickedLink: clickedLink,
    idToDisplay: idToDisplay,
    isStdinId: isStdinId,
    setOrigin: setOrigin,
    originOf: originOf,
    isOutsideRoot: isOutsideRoot,
    rootDir: rootDir,
    rootPrefix: rootPrefix,
    urlToId: urlToId,
    resolvePath: resolvePath,
    cornerStack: cornerStack,
    // ⌘⇧W と、タブが 1 枚も無いときの ⌘W（tabs.js の closeAt）が使う。
    closeWindow: closeWindow
  };
})();
