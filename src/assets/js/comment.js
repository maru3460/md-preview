// プレビューにコメント → まとめてコピーして Claude Code へ貼る機能。<head> に inline され
// window.MdComment を公開する。folder.js が init() で入出力を渡す。
// コメントの真実は JS 配列 comments[] が持ち、DOM のマーカーは表示のための
// 派生物（ホットリロードで消えても配列から redraw() で貼り直す）。
//
// 対象ユニットは html.rs が振った [data-src-line] を持つ要素（見出し・段落・リスト項目・
// 表の行・引用・コードブロック）。クリックで最寄り 1 ユニット、ドラッグで複数行レンジ。
//
// 安全性: クリップボード書き込みは MdCommon.copyText に一本化している。
// data-src-line は数値のみで、コメント本文/引用は textContent 経由でしか DOM に入れない。
(function() {
  // トップのフレームでなければ何もしない（理由は html.rs の PAGE_SCRIPTS）。
  if (window.top !== window) return;
  // ── 状態（配列がコメントの真実） ──────────────────────────────
  var comments = [];      // { id, file, raw, startLine, startNth, endLine, endNth, quote, body }
  var nextId = 1;
  var mode = false;       // コメントモードの ON/OFF（全モード共通・ファイル切替で保持）
  var opts = null;        // { getContainer, getFile }
  var host = null;        // いま DOM を触っている相手（下の 2 つのどちらか）。
  var domHost = null;     // md のプレビュー・raw・非 md のソースビュー
  var frameHost = null;   // html のレンダリング表示（本文が iframe の中）

  // ドラッグ選択の途中状態。
  var dragging = false;
  var dragStartUnit = null;
  var dragEndUnit = null; // ドラッグ中に最後に塗った端。埋め込みの上で離しても範囲を保つ
  var dragUnits = null;   // ドラッグ開始時のユニット配列スナップショット（毎 mousemove の全走査を避ける）
  var handleUnit = null;  // 「+」ハンドルが今指しているユニット

  // ── 環境ヘルパ ────────────────────────────────────────────────
  // ユニット走査の起点。どこを本文とみなすかは host（comment-host.js）が持つ。
  function rootEl() { return host ? host.root() : null; }

  // 本文が差し替わるたびに、DOM を触る相手を選び直す。html のレンダリング表示だけは
  // 本文が iframe の中にあるので、同じ契約の別実装へ渡す。
  function pickHost() {
    var c = opts && opts.getContainer ? opts.getContainer() : null;
    // 本文に同じクラスの iframe を書かれても FrameHost へ移らないよう、サーバが作った枠だけを見る。
    var next = (c && MdCommon.appHtmlFrames(c).length) ? frameHost : domHost;
    if (next === host) return;
    // 前の相手に描いたものを消してから渡す。FrameHost の枠もバッジも親のレイヤに
    // 浮いていて、本文が md へ戻っても自分では消えない。この 2 行を渡す前に呼ぶ
    // ——`redraw` も片付けるが、あちらが呼ぶのは**渡した後の相手**のものなので届かない。
    if (host) {
      host.clearPaint('marked', 'selecting', 'kbcursor', 'anchor', 'flash');
      host.clearPlaced();
    }
    host = next;
    // 相手が変わればユニットも別物。前の本文を指したままのカーソルは捨てる——
    // iframe の中の要素は iframe が外れた後も `isConnected` を返すので、redraw の
    // 「宙に浮いたカーソルを立て直す」分岐に引っかからない。
    clearKb();
    // モードは相手より長生きする。渡した先にもいまの状態を伝える。
    host.setMode(mode);
  }
  // 現在ファイルの識別子（絶対パス）。file:line の file 部の元になる。
  function currentFile() {
    var f = opts && opts.getFile ? opts.getFile() : null;
    return f || '';
  }

  // いま raw 表示（⌘R）で見ているか。コメントを付けた表示を覚えるのに使う。
  // 非 md ファイルのソース表示は「その人の通常表示」なので false——raw トグル自体が
  // 無いファイルなので、巡回で切り替える相手もない。
  function isRawView() { return !!(window.MdRaw && MdRaw.isActive && MdRaw.isActive()); }
  // 現在ファイルで raw トグルが意味を持つか（md なら true、非 md は false）。
  function rawAvailable() { return !!(window.MdRaw && MdRaw.isAvailable && MdRaw.isAvailable()); }

  // コメントが「今の表示」のものか。本文への描画（マーカー/バッジ/埋め込み/ホバー）は
  // 付けた表示と現在の表示が一致するものだけに絞る——raw の行コメントがプレビューの
  // ブロック全体に落ちる（コードや mermaid の全体に色帯が付く）粗い錨を見せない。
  // サイドバー一覧は全件出す（横断インデックス。n/p・クリックが表示ごと切り替えて
  // 着地する）。非 md のソースビューは表示が 1 つしかないので常に一致。
  function inCurrentView(c) {
    if (!rawAvailable()) return true;
    return !!c.raw === isRawView();
  }

  // ── raw / ソース表示の行ユニット ──────────────────────────────
  // ソース表示（raw トグル・非 md ファイル）は common.js の wrapSourceLines が本文の
  // 差し替え時に常時「1 行 = 1 <div>（[data-src-line] 付き）」へ包み直すので、既存の
  // ユニット処理がそのまま raw にも効く。行が本物の要素なので、埋め込み（カードの
  // 兄弟挿入）も他のユニットと同じに動く。掴めない表示（行数が多すぎて包まれなかった
  // ソース）の案内はサイドバーの常設ヒント（renderSide）が持つ。

  // モード中かつ錨れるか。git 差分・巨大ソース・行を刻めなかった html はユニットが
  // 1 個も無いのでここが false になり、keymap の j / k がスクロールへ戻る。
  // 「錨れるか」と「錨れない理由」を 2 つの関数に分けない——片方だけ直したときに
  // 「付けられないのに案内が出ない」がまた起きる。host.reason() が唯一の判定。
  function canAnchor() { return mode && !!host && host.reason() === null; }

  // ── ユニット/引用の抽出 ───────────────────────────────────────
  // ユニットの走査と行→ユニットの対応付けは common.js が持つ。読み位置の持ち回り
  // （raw ⇄ 通常の切替）も同じ規則で錨るので、実装を 2 つに分けない。
  var unitStart = MdCommon.unitStart;
  var unitNth = MdCommon.unitNth;
  var allUnits = MdCommon.allUnits;
  var unitAtLine = MdCommon.unitAtLine;
  var cmpPos = MdCommon.cmpPos;
  var unitEndPos = MdCommon.unitEndPos;
  // 始まりの位置は要素ごとに覚えておく。貼り直し（redraw）はコメント 1 件ごとに全ユニットの
  // 位置を比べるので、毎回属性を読み直すと「ユニット数 × コメント数」回の parseInt になる
  // （5 万ユニット・30 件で 1 回の貼り直しが 140ms 台）。行番号は配信時やソースを包むときに
  // 1 度だけ付くもので、付いた後に変わらない。
  var startPosCache = new WeakMap();
  function unitStartPos(u) {
    var p = startPosCache.get(u);
    if (!p) { p = MdCommon.unitStartPos(u); startPosCache.set(u, p); }
    return p;
  }

  // ── 範囲（コメントが指す位置の始まりと終わり） ──────────────────
  // 行だけでなく「その行で何番目のユニットか」も持つ。改行を入れずに出力された html は
  // 1 行に見出しも段落も並ぶので、行だけだと行の途中の要素を指せない（#90）。
  // 持ち方はコメント本体と同じ平らな { startLine, startNth, endLine, endNth }——一覧や
  // 全部コピーは startLine / endLine をそのまま読む。比べるときだけ位置の形に組み直す。
  // 番号の無い範囲（行の取れないコメント）は先頭へ寄せる。並べ替えで NaN を出さないため。
  function rangeStart(r) { return { line: r.startLine || 0, nth: r.startNth || 1 }; }
  function rangeEnd(r) { return { line: r.endLine || r.startLine || 0, nth: r.endNth || 1 }; }

  // 2 ユニット（クリックなら同一）が張る範囲。
  function rangeOf(u1, u2) {
    var s1 = unitStartPos(u1), s2 = unitStartPos(u2);
    var e1 = unitEndPos(u1), e2 = unitEndPos(u2);
    var s = cmpPos(s1, s2) <= 0 ? s1 : s2;
    var e = cmpPos(e1, e2) >= 0 ? e1 : e2;
    return { startLine: s.line, startNth: s.nth, endLine: e.line, endNth: e.nth };
  }

  // 範囲 r に完全に収まるユニットのうち、他の対象ユニットに入れ子で
  // ない「トップレベル」だけを返す。引用テキストの二重取りを防ぐ。
  // units は allUnits() で事前取得した配列（毎回 querySelectorAll しないため）。
  function unitsInRange(units, r) {
    var rs = rangeStart(r), re = rangeEnd(r);
    var inRange = units.filter(function(u) {
      var us = unitStartPos(u);
      // 終わりの位置（中のユニットを辿る）は、始まりが範囲に入るものだけで求める。
      // ソース表示は 1 万行まで 1 行 1 ユニットなので、全部で求めると重い。
      return cmpPos(us, rs) >= 0 && cmpPos(us, re) <= 0 && cmpPos(unitEndPos(u), re) <= 0;
    });
    var set = new Set(inRange);
    return inRange.filter(function(u) {
      var p = u.parentElement;
      while (p) { if (set.has(p)) return false; p = p.parentElement; }
      return true;
    });
  }

  // 1 ユニットの引用テキスト。コードは行を保つ、散文は空白を畳む。
  // 💬 バッジ・Copy ボタン・ファイル名ラベルといった UI チップは引用に混ぜない
  // （クローンから取り除いてから textContent を読む）。
  function unitQuote(u) {
    // ソース行（1 行 1 ユニット、中身は行の実テキスト）はコード扱いにして
    // インデント・連続空白を保つ（散文側の分岐に落ちると 1 個の空白に畳まれる）。
    var isCode = u.classList.contains('code-wrapper') || u.tagName === 'PRE' ||
                 u.classList.contains('md-src-row');
    var clone = u.cloneNode(true);
    clone.querySelectorAll('.md-cmt-badge, .md-cmt-embed, .copy-btn, .code-filename').forEach(function(n) { n.remove(); });
    var text = clone.textContent || '';
    if (isCode) return text.replace(/\s+$/, '');
    return text.replace(/\s+/g, ' ').trim();
  }

  // 2 ユニット（クリックなら同一）からコメント対象を組み立てる。
  function computeTarget(u1, u2) {
    var r = rangeOf(u1, u2);
    var root = rootEl();
    var units = root ? unitsInRange(allUnits(root), r) : [];
    if (!units.length) units = [u1];
    // 引用は 1 ユニット 1 行。中身が空になるユニットは落とすが、ソース表示の空行は
    // ソースの一部なので残す（詰めると引用と実際の行がずれる）。
    var quote = units.map(function(u) { return { u: u, q: unitQuote(u) }; })
      .filter(function(x) { return x.q || x.u.classList.contains('md-src-row'); })
      .map(function(x) { return x.q; })
      .join('\n');
    // アンカー（マーカー/ポップオーバーの基準）は開始行のユニット。
    var anchor = units[0];
    return {
      startLine: r.startLine, startNth: r.startNth, endLine: r.endLine, endNth: r.endNth,
      quote: quote, anchorEl: anchor
    };
  }

  // ── コメント CRUD ─────────────────────────────────────────────
  // `t.file` は**入力欄を開いた時点**のファイル。保存した瞬間の `currentFile()` を
  // 使ってはいけない。入力欄は本文の差し替えを生き延びるので（転送・⌘P）、
  // 保存時に引くと**前のファイルの行番号で、いま開いているファイルに**コメントが付く。
  // ⌘P はオーバーレイのゲートを持たないので、転送が無くても踏める道だった。
  function addComment(t, body) {
    comments.push({
      id: nextId++,
      file: t.file || currentFile(),
      // どの表示で付けたか。n/p のジャンプで同じ見え方へ戻すのに使う（raw は 1 行
      // 単位、プレビューは段落単位なので、着地先が変わると指しているものも変わる）。
      raw: t.raw !== undefined ? t.raw : isRawView(),
      startLine: t.startLine,
      startNth: t.startNth,   // 範囲の持ち方は「範囲」の節を参照
      endLine: t.endLine,
      endNth: t.endNth,
      quote: t.quote,
      body: body
    });
    anchorScroll(redraw);
  }
  function updateComment(id, body) {
    var c = findComment(id);
    if (c) { c.body = body; anchorScroll(redraw); }
  }
  function deleteComment(id) {
    comments = comments.filter(function(c) { return c.id !== id; });
    anchorScroll(redraw);
  }
  function clearAll() {
    comments = [];
    reviewId = null;
    anchorScroll(redraw);
  }
  function findComment(id) {
    for (var i = 0; i < comments.length; i++) if (comments[i].id === id) return comments[i];
    return null;
  }
  // 現在ファイルで、ユニットの範囲と重なるコメント一覧（ホバープレビュー用）。
  // 開始行だけで見ると、raw（1 行 1 ユニット）で段落の途中の行に付けたコメントが、
  // プレビュー側の段落ユニット（開始〜終了行）にホバーしても出てこない。
  function commentsCoveringUnit(u) {
    var us = unitStartPos(u), ue = unitEndPos(u);
    var file = currentFile();
    return comments.filter(function(c) {
      if (c.file !== file || !inCurrentView(c)) return false;
      return cmpPos(rangeStart(c), ue) <= 0 && cmpPos(rangeEnd(c), us) >= 0;
    // 先頭が e / x の対象になる。このユニットの中から始まるコメントを、外側の入れ物
    // （セルに対する表の行）に付いたものより先にする——いま枠が乗っているのはこのユニット。
    // その中では位置順にして、大きなユニット（長いコードブロック等）に複数のコメントが
    // 重なるときに追加順で変わらないようにする。
    }).sort(function(a, b) {
      var ai = cmpPos(rangeStart(a), us) >= 0, bi = cmpPos(rangeStart(b), us) >= 0;
      if (ai !== bi) return ai ? -1 : 1;
      return cmpPos(rangeStart(a), rangeStart(b));
    });
  }

  // ── ジャンプ（パネル項目 → 本文の file:line） ─────────────────
  function flashUnit(u) {
    if (!u) return;
    host.paint(u, 'flash', true);
    setTimeout(function() { host.paint(u, 'flash', false); }, 1400);
  }
  // ユニットへ着地する（スクロール＆点滅）。モード中はキーボード・カーソルも
  // 着地点へ移す（e/x の対象＝視覚的な現在地を一致させる）。
  function landOn(u) {
    if (!u) return null;
    // 差し替え直後の読み位置の追随に手を離させる。表示を切り替えてから飛ぶ経路
    // （applyView → 差し替え → landWhenReady）では、追随を張った後にこのジャンプが
    // 来るので、言わないと高さが落ち着いた時点で元の位置へ引き戻される。
    MdCommon.dropScrollHold();
    u.scrollIntoView({ block: 'center', behavior: 'smooth' });
    flashUnit(u);
    if (mode) landKbCursor(u);
    return u;
  }
  // コメント（または入力欄の的）の開始位置のユニット。同じ行に並んだユニットからは
  // 付けたときの番号のものを選ぶ。
  function startUnitOf(c) { return unitAtLine(rootEl(), c.startLine, null, c.startNth); }

  // 差分（⌘D）が出ているか。行の錨を持たないので、出たままでは着地できない。
  function diffShown() { return !!(window.MdDiff && MdDiff.isActive && MdDiff.isActive()); }
  // コメントを付けた表示と今の表示が違うか（違えば applyView が切り替える）。
  function viewWillChange(c) {
    if (!!c.raw && rawAvailable()) return !isRawView();
    return isRawView() || diffShown();
  }
  // コメントを付けた表示（raw / 通常）へ切り替える。切り替えたら true。
  function applyView(c) {
    if (!viewWillChange(c)) return false;
    // raw を出す / 畳む: raw のトグルが他モード（差分）も畳むので、差分は触らない。
    if (!!c.raw && rawAvailable()) { MdRaw.toggle(); return true; }
    if (isRawView()) { MdRaw.toggle(); return true; }
    MdDiff.toggle();
    return true;
  }
  // 目的の表示に本文が入れ替わったか。isActive() はトグル直後に立つが、本文の差し替えは
  // フェッチ後なので、錨の種類（行ユニットかどうか）も見て「入れ替わり済み」を判定する。
  function viewSettled(c, u) {
    if (!rawAvailable()) return true;
    var want = !!c.raw;
    return isRawView() === want && u.classList.contains('md-src-row') === want;
  }

  // ジャンプの世代トークン。新しいジャンプが始まったら古いリトライ連鎖を無効化する
  // （連続で別ファイルへ飛んだとき、前のリトライが別ファイルの同じ行番号へ誤着地するのを防ぐ）。
  var jumpGen = 0;
  // 本文の差し替え世代（MdCommon.hydrate のたびに増える）。
  function bodyGen() { return (window.MdCommon && MdCommon.bodyGen) ? MdCommon.bodyGen() : 0; }

  // 目的のファイルと表示が揃ってから着地する。ファイルを開くのも表示の切り替えも非同期で、
  // 本文が差し替わる前にスクロールしても folder / viewmode 側のスクロール復元で流れてしまう。
  // しかも `currentFile()` は差し替えより先に切り替わる（folder.js は currentFilePath を
  // 同期で更新し、本文はフェッチ後に流し込む）ので、ファイル名だけでは「もう目的ファイルの
  // DOM か」を判断できない——**本文の差し替え世代が進んだか**で見る。
  //  ・自分より新しいジャンプが始まったら中断（world 不一致）
  //  ・表示（raw / 通常）の切り替えは目的ファイルの本文が出てから。raw の可否は現在ファイル
  //    基準だし、開くのと同時に切り替えるとフェッチが二重に走って遅い方が勝ってしまう
  //  ・切り替えたら、その差し替えもまた待ってから着地する
  // st は { waitGen: この世代を超える差し替えを待つ（null なら待たない）, switched: 表示を
  // 合わせ終わったか }。
  function landWhenReady(c, tries, gen, st) {
    if (gen !== jumpGen) return;                 // 追い越された
    var next = function() {
      if (tries > 0) { setTimeout(function() { landWhenReady(c, tries - 1, gen, st); }, 60); return; }
      // 待っても揃わないとき（巨大ファイルで行ユニットを作らない等）は、いま出ている
      // 表示のいちばん近いユニットへ落とす。何も出ないより位置が分かる方がよい。
      if (currentFile() === c.file) landOn(startUnitOf(c));
    };
    if (currentFile() !== c.file) return next();
    if (st.waitGen !== null && bodyGen() <= st.waitGen) return next();   // まだ前の本文
    st.waitGen = null;
    if (!st.switched) {
      st.switched = true;
      if (applyView(c)) { st.waitGen = bodyGen(); return next(); }
    }
    var u = startUnitOf(c);
    if (u && viewSettled(c, u)) { landOn(u); return; }
    next();
  }
  // コメントの file:line へ飛ぶ。別ファイルは開いてから、付けた表示
  // （raw / 通常）が違えば切り替えてから着地する。
  function gotoComment(c) {
    if (!c.startLine) return;
    jumpGen++;
    var st = { waitGen: null, switched: false };
    if (c.file && c.file !== currentFile()) {
      // 開く入口を渡されていない呼び出し元からは移れないので何もしない。
      if (!opts || typeof opts.openFile !== 'function') return;
      st.waitGen = bodyGen();   // 目的ファイルの本文が届くまで待つ
      opts.openFile(c.file);
    }
    landWhenReady(c, 40, jumpGen, st);
  }

  // n / p でコメントを file→行順に巡回してジャンプ（マウス無しのレビュー導線）。
  // 巡回対象は index ではなく id で覚える（追加/削除/再ソートを跨いでも同じコメントを指す）。
  var reviewId = null;
  function jumpToComment(delta) {
    var list = sortedComments();
    if (!list.length) { toast('コメントはまだありません'); return; }
    var i = -1;
    if (reviewId != null) {
      for (var n = 0; n < list.length; n++) { if (list[n].id === reviewId) { i = n; break; } }
    }
    i = (i < 0) ? (delta < 0 ? list.length - 1 : 0) : i + delta;
    if (i < 0) i = list.length - 1;
    if (i >= list.length) i = 0;
    var c = list[i];
    reviewId = c.id;
    gotoComment(c);
    // サイドバー一覧も巡回対象へ追従させる（強ハイライト＋見える位置へスクロール）。
    updateSideHighlights();
    for (var s = 0; s < sideItems.length; s++) {
      if (sideItems[s].c.id === c.id) { sideItems[s].el.scrollIntoView({ block: 'nearest' }); break; }
    }
    toast((i + 1) + ' / ' + list.length + '  ' + locLabel(c) + (c.raw ? ' (raw)' : ''));
  }

  // いま操作対象のコメント（キーボードの e / x 用）。n/p 直後はその巡回対象、
  // そうでなければキーボード・カーソルが乗っているユニットのコメント。
  function currentComment() {
    if (reviewId != null) {
      var c = findComment(reviewId);
      if (c) return c;
    }
    if (kbCursor && kbCursor.isConnected) {
      var here = commentsCoveringUnit(kbCursor);
      if (here.length) return here[0];
    }
    return null;
  }
  // e: 対象コメントを編集。錨が今の表示に出ていればその場、違うファイル / 違う表示
  // （raw ↔ プレビュー）なら合わせてから開く。
  function editCurrent() {
    var c = currentComment();
    if (!c) { toast('編集するコメントがありません'); return; }
    var anchor = (c.file === currentFile()) ? startUnitOf(c) : null;
    if (anchor && viewSettled(c, anchor)) { openEditPopover(anchor, c); return; }
    // 同じファイル・同じ表示のまま錨が無い（行が消えた / 巨大ファイルで行ユニットを作らない）
    // なら、待っても出てこないのでその場で錨無しで開く。
    if (c.file === currentFile() && !viewWillChange(c)) { openEditPopover(null, c); return; }
    // ファイル / 表示を合わせて、錨が出るのを待ってから編集を開く。gotoComment と同じ
    // jumpGen を捕捉し、その後に別ジャンプが始まったら中断（古い対象で誤って開かない）。
    gotoComment(c);
    var myGen = jumpGen;
    var tries = 40;
    (function waitEdit() {
      if (myGen !== jumpGen) return;   // 追い越された
      if (c.file === currentFile()) {
        var a = startUnitOf(c);
        if (a && viewSettled(c, a)) { openEditPopover(a, c); return; }
      }
      if (tries-- > 0) { setTimeout(waitEdit, 60); return; }
      // 待っても錨が出ないとき（行コメントを出さない巨大ファイルなど）は
      // 錨無しで開く。編集そのものはできる。
      openEditPopover(null, c);
    })();
  }
  // x: 対象コメントを削除（確認なしの方針。トーストで結果を返す）。
  function deleteCurrent() {
    var c = currentComment();
    if (!c) { toast('削除するコメントがありません'); return; }
    deleteComment(c.id);
    if (reviewId === c.id) reviewId = null;   // 消したコメントは巡回対象から外す
    toast('コメントを削除しました');
  }
  // X: 全ファイルのコメントを全消去（パネルの「全消去」と同じ実処理）。確認は挟まない
  // ——「全部コピー（y）してから消して、指示を書き直してまた付ける」が主な流れなので、
  // 都度の確認は邪魔になる。代わりに消した件数をトーストに出して、事故に気付ける形にする。
  function deleteAll() {
    var n = comments.length;
    if (!n) { toast('コメントはまだありません'); return; }
    clearAll();
    toast(n + ' 件を全消去しました');
  }

  // 短いフィードバックの浮遊トースト（キーボード操作の結果をボタン無しで返す）。
  // 実体は MdCommon.toast（選択即コピーと同じものを共有する）。呼び出しが多いので
  // ここでは名前だけ短く借りる。
  function toast(msg) { MdCommon.toast(msg); }

  // ── マーカー描画（配列 → DOM） ────────────────────────────────
  // コメント id -> マーカーを付けた要素。スクロールごとの inview 判定で使い回す
  // （毎フレーム全ユニットを走査すると、行ユニットが数千ある raw 表示で重くなる）。
  var markEls = {};

  function redraw() {
    pickHost();
    var root = rootEl();
    if (root) {
      host.clearPaint('marked');
      host.clearPlaced();
      markEls = {};
      // 錨の要素 -> { el, list }。行番号ではなく解決後の要素で束ねる——raw の別々の行に
      // 付けたコメントが、プレビューでは同じ段落へ落ちることがあるため（💬 が 2 個並ぶ）。
      var slots = new Map();
      var file = currentFile();
      var fileComments = comments.filter(function(c) { return c.file === file && inCurrentView(c); });
      // 素の閲覧（モード外・このファイルにコメント 0 件）ではユニットの全走査をしない。
      // ソースビューは常時 1 行 1 要素なので、1 万行なら 1 万ユニットの走査になるため。
      var all = (mode || fileComments.length) ? allUnits(root) : [];
      // インライン埋め込みはモード中だけ。錨の要素 -> そこに出すコメント配列。
      var embedSlots = mode ? new Map() : null;
      fileComments.forEach(function(c) {
        var units = unitsInRange(all, c);
        if (!units.length) {
          var one = unitAtLine(root, c.startLine, all, c.startNth);
          if (one) units = [one];
        }
        units.forEach(function(u) { host.paint(u, 'marked', true); });
        markEls[c.id] = units;
        var anchor = units[0];
        if (anchor) {
          var slot = slots.get(anchor);
          if (!slot) { slot = { el: anchor, list: [] }; slots.set(anchor, slot); }
          slot.list.push(c);
        }
        // 埋め込みは範囲の最後のユニットの直後に出す（GitHub 風）。ソース表示の行も
        // 本物の要素（1 行 1 <div>）なので、他ユニットと同じ兄弟挿入がそのまま効く。
        if (embedSlots) {
          var tail = units[units.length - 1];
          if (tail) {
            var elist = embedSlots.get(tail);
            if (!elist) { elist = []; embedSlots.set(tail, elist); }
            elist.push(c);
          }
        }
      });
      // 埋め込みを先に置く。置けたかどうかでバッジを出すかが決まるため。
      var embedsShown = false;
      if (embedSlots) {
        embedSlots.forEach(function(list, tail) {
          var card = buildEmbed(list.slice().sort(byFileLine));
          host.place(tail, card, 'embed');
          // 本当に本文へ入ったか。html の iframe は他人のレイアウトに兄弟を挿せないので
          // 置かずに捨てる（`place` が no-op）。契約に「埋め込みを出せるか」を足すより、
          // 置いた結果を見るほうが実態と食い違わない。
          if (card.isConnected) embedsShown = true;
        });
      }
      // 💬 バッジは、同じ情報が埋め込みで本文に出ているなら要らない（二重になる）。
      // 埋め込みを出せない相手（html の iframe）では、モード中もバッジが唯一の目印
      // ——本文はサイドバー一覧で読む、という html 側の約束がこれで成り立つ。
      if (!mode || !embedsShown) slots.forEach(function(slot) {
        var badge = document.createElement('span');
        badge.className = 'md-cmt-badge';
        badge.setAttribute('contenteditable', 'false');
        badge.textContent = slot.list.length > 1 ? ('💬' + slot.list.length) : '💬';
        // 載せ先がユニットの外（ソースのガター・親のオーバーレイ）になることがあるので、
        // 指している行をバッジ自身に持たせる。ホバープレビューが closest で辿れないため。
        badge.__mdUnit = slot.el;
        badge.addEventListener('click', function(e) {
          e.stopPropagation();
          // 複数件でもパネル（モード）を確実に開いた上で、先頭コメントの編集を開く。
          // 残りはパネル一覧で編集/削除できる（モード外クリックでも無反応にしない）。
          if (!mode) setMode(true);
          openEditPopover(slot.el, slot.list[0]);
        });
        host.place(slot.el, badge, 'badge');
      });

      // 本文が入れ替わった可能性があるのでユニット配列キャッシュを捨てる。
      invalidateKbUnits();
      // モード中は、リロード/ファイル切替で宙に浮いたキーボード・カーソルを立て直す。
      // 同一 DOM の add/delete では kbCursor は生きているので触らない。
      //
      // `isConnected` では見分けられない。あれは「自分の文書に繋がっているか」なので、
      // iframe ごと本文から外れても true を返し続ける（html → html の切替で、前のページの
      // 要素を指したまま枠が残り、Enter がその行番号で新しいファイルに付いてしまう）。
      // いま本文になっている木に居るか、で見る。
      if (mode) {
        // 錨れない表示になったらカーソルを畳む。**ユニットの有無では見ない**——iframe が
        // リンク先へ移った後は、行は刻まれているのに錨ってはいけない（付けると遷移先の
        // 行番号を元のファイルの識別子で保存してしまう）。掴めないのに枠だけ出ている
        // 状態を作らない。
        if (!canAnchor()) {
          clearKb();
        } else if (kbCursor && !root.contains(kbCursor)) {
          // 同じ位置のユニットへ戻す（その番号が無くなっていれば同じ行へ）。
          var reU = unitAtLine(root, unitStart(kbCursor), null, unitNth(kbCursor));
          if (reU) { kbCursor = null; landKbCursor(reU); }
          else { clearKb(); initKbCursor(); }
        } else if (!kbCursor) {
          initKbCursor();
        }
      }
    }
    renderPanel();
  }

  // ホットリロード後などに markers を貼り直す（配列は生きている）。
  function reanchor() { redraw(); syncPopoverAway(); }

  // 入力欄の的と、いま見えているファイルがズレている間だけ隅へ寄せる。段落に寄り添った
  // 吹き出しのまま他人の本文の上に居ると、錨のふりを続けることになって「何に書いて
  // いるのか」が読めない。
  //
  // **状態が変わったときだけ、にしない。** 同じファイルのまま本文が作り直される経路
  // （ホットリロード・⌘R の往復）でも錨は外れるので、毎回引き直さないと入力欄が
  // 画面に貼り付いたまま段落に付いてこなくなる。すぐ隣の `redraw` が同じ状況で
  // `kbCursor` を引き直しているのと揃える。
  //
  // 寄るときにインラインの座標は消さない。away の CSS は `!important` で勝つので
  // 消す必要が無いし、消すと「帰ってきたが錨が見つからない」ときに置き場所を失って
  // 左上へ飛ぶ。
  function syncPopoverAway() {
    if (!popover) return;
    var away = !!(popoverTarget && popoverTarget.file && popoverTarget.file !== currentFile());
    popover.classList.toggle('md-cmt-popover--away', away);
    if (away) return;
    // 同じファイルに居る。本文は作り直されているので、同じ行のユニットへ錨を張り直す。
    var u = popoverTarget && popoverTarget.startLine
      ? startUnitOf(popoverTarget) : null;
    // 見つからないなら位置を触らない。外れた要素の矩形は全部 0 なので、測り直すと
    // 入力欄が左上へ飛ぶ（退避中に対象の行が消えた・巨大ソースで行ユニットが無い）。
    if (!u) return;
    popoverAnchor = u;
    positionPopover(popover, u);
  }

  // ── インライン埋め込み（モード中、アンカー直下に出す GitHub 風の表示） ──
  // ユニットの「兄弟」として直後に差し込む（子に入れるとユニット自身のレイアウトを
  // 壊すため）。data-src-line を持たせず contenteditable=false にして（バッジと同じ
  // 扱い）、クリック/ドラッグ/j·k のユニット選択の対象から外す。真実は comments[] の
  // ままで、これも redraw が毎回貼り直す派生物（ホットリロードにもそのまま乗る）。
  function buildEmbed(list) {
    var box = document.createElement('div');
    box.className = 'md-cmt-embed';
    box.setAttribute('contenteditable', 'false');
    list.forEach(function(c) {
      var item = document.createElement('div');
      item.className = 'md-cmt-embed-item';

      var head = document.createElement('div');
      head.className = 'md-cmt-embed-head';
      var loc = document.createElement('span');
      loc.className = 'md-cmt-embed-loc';
      // レンジコメントは最後のユニットの下に出るので、どこからの範囲かを行で示す。
      loc.textContent = '💬 ' + locLabel(c);
      head.appendChild(loc);
      var edit = document.createElement('button');
      edit.type = 'button';
      edit.className = 'md-cmt-link';
      edit.textContent = '編集';
      edit.addEventListener('click', function(e) {
        e.stopPropagation();
        // 錨は埋め込み自身ではなく直前のユニットにする——埋め込みは redraw のたびに
        // 作り直される使い捨てで、開いている間にホットリロード等の redraw が走ると
        // 錨が宙に浮いてスクロール追従が壊れる。範囲の最後のユニット（＝埋め込みの
        // 直前）なら位置はほぼ同じままで、バッジ/一覧の編集と同じ耐久性になる。
        var units = markEls[c.id];
        var anchor = (units && units[units.length - 1]) || startUnitOf(c);
        openEditPopover(anchor, c);
      });
      var del = document.createElement('button');
      del.type = 'button';
      del.className = 'md-cmt-link md-cmt-link-danger';
      del.textContent = '削除';
      del.addEventListener('click', function(e) {
        e.stopPropagation();
        if (reviewId === c.id) reviewId = null;
        deleteComment(c.id);
      });
      head.appendChild(edit);
      head.appendChild(del);
      item.appendChild(head);

      var body = document.createElement('div');
      body.className = 'md-cmt-embed-body';
      body.textContent = c.body;
      item.appendChild(body);
      box.appendChild(item);
    });
    return box;
  }

  // ── ポップオーバー（新規/編集の textarea） ───────────────────
  var popover = null;
  var popoverAnchor = null;  // スクロール追従の基準要素
  var popoverPrevFocus = null;  // 開く前のフォーカス（閉じたら戻す）

  function closePopover() {
    popoverTarget = null;
    if (!popover) return;
    popover.remove();
    popover = null;
    popoverAnchor = null;
    // 開く前のフォーカスへ戻す（キーボード操作で迷子にならないように）。
    var prev = popoverPrevFocus;
    popoverPrevFocus = null;
    if (prev && typeof prev.focus === 'function' && document.contains(prev)) {
      try { prev.focus({ preventScroll: true }); } catch (e) { prev.focus(); }
    }
  }

  // いま開いている入力欄が何に書いているか。裏のファイルが変わったことを見分けるのに
  // 使う（`popoverAnchor` は DOM の錨で、こちらは file:line の的）。
  var popoverTarget = null;

  function buildPopover(anchorEl, initialBody, onSave, target) {
    // closePopover が prevFocus を消すので、開く前のフォーカスを先に退避する。
    var prevFocus = document.activeElement;
    closePopover();
    popoverPrevFocus = prevFocus;
    popoverAnchor = anchorEl;
    popoverTarget = target || null;
    var pop = document.createElement('div');
    pop.className = 'md-cmt-popover';
    pop.id = 'md-cmt-popover';   // MdCommon.isOverlayOpen が O(1) で存在を見るため
    pop.setAttribute('role', 'dialog');
    pop.setAttribute('aria-label', 'コメントを入力');
    pop.addEventListener('mousedown', function(e) { e.stopPropagation(); });

    // 何に書いているかを入力欄自身に出す。入力欄は本文の差し替えを生き延びるので
    // （転送・⌘P・ツリー）、裏が別ファイルになっても対象は読み取れる必要がある。
    // 保存先はここに出ている値そのもの（開いた時点で焼き付けてある）。
    if (target) {
      var head = document.createElement('div');
      head.className = 'md-cmt-popover-target';
      var label = (window.MdCommon && MdCommon.idToDisplay)
        ? MdCommon.idToDisplay(target.file) : target.file;
      var lines = target.endLine && target.endLine !== target.startLine
        ? target.startLine + '-' + target.endLine : target.startLine;
      var where = document.createElement('span');
      where.className = 'md-cmt-popover-where';
      where.textContent = label + ':' + lines;
      head.appendChild(where);
      // 裏が別のファイルになっている間だけ出る帰り道。塞いで行かせないのではなく、
      // 行ったうえで戻れる形にする（確認しに行くのはコメントを書く作業の一部）。
      var back = document.createElement('button');
      back.type = 'button';
      back.className = 'md-cmt-popover-back';
      back.textContent = '↩ 戻る';
      back.addEventListener('click', function() { if (popoverTarget) gotoComment(popoverTarget); });
      head.appendChild(back);
      pop.appendChild(head);
    }

    var ta = document.createElement('textarea');
    ta.className = 'md-cmt-textarea';
    ta.value = initialBody || '';
    ta.placeholder = 'コメント… (⌘+Enter で保存 / Esc で取消)';
    pop.appendChild(ta);

    // 入力に合わせて縦へ自動で伸ばす（上限は画面の 40%。超えたらスクロール）。
    // 伸びたら再配置して画面内に収める。手動リサイズは自動グローと競合するので
    // 持たない（CSS 側で resize: none）。
    function autoGrow() {
      var cap = Math.round(window.innerHeight * 0.4);
      ta.style.height = 'auto';
      ta.style.height = Math.min(ta.scrollHeight, cap) + 'px';
      ta.style.overflowY = ta.scrollHeight > cap ? 'auto' : 'hidden';
      positionPopover(pop, popoverAnchor);
    }
    ta.addEventListener('input', autoGrow);

    var actions = document.createElement('div');
    actions.className = 'md-cmt-actions';
    var save = document.createElement('button');
    save.type = 'button';
    save.className = 'md-cmt-btn md-cmt-btn-primary';
    save.textContent = '保存';
    var cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.className = 'md-cmt-btn';
    cancel.textContent = '取消';
    actions.appendChild(cancel);
    actions.appendChild(save);
    pop.appendChild(actions);

    function commit() {
      var body = ta.value.trim();
      if (!body) { closePopover(); return; }
      onSave(body);
      closePopover();
    }
    save.addEventListener('click', commit);
    cancel.addEventListener('click', closePopover);
    // Esc（取消）の受け手は MdCommon が一括で持つ。
    ta.addEventListener('keydown', function(e) {
      if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') { e.preventDefault(); commit(); }
    });

    document.body.appendChild(pop);
    autoGrow();   // 編集時の長文も開いた時点でちょうどの高さにする
    positionPopover(pop, anchorEl);
    popover = pop;
    setTimeout(function() { ta.focus(); }, 0);
  }

  // アンカー要素の近く（右上寄り）に置き、画面端ではフリップして収める。
  function positionPopover(pop, anchorEl) {
    // 本文が差し替わると錨は DOM から外れる（転送・⌘P で入力欄だけが残る）。
    // 外れた要素の矩形は全部 0 なので、測り直すと入力欄が左上へ飛ぶ。置いたままにする。
    if (anchorEl && !anchorEl.isConnected && pop.style.left) return;
    var rect = host.rectOf(anchorEl) || { left: 40, top: 40, right: 40, bottom: 60 };
    var pw = pop.offsetWidth, ph = pop.offsetHeight;
    var x = rect.left;
    var y = rect.bottom + 6;
    if (x + pw > window.innerWidth - 8) x = Math.max(8, window.innerWidth - pw - 8);
    if (y + ph > window.innerHeight - 8) y = Math.max(8, rect.top - ph - 6);
    pop.style.left = x + 'px';
    pop.style.top = y + 'px';
  }

  function openNewPopover(target) {
    // 開いた時点のファイルを的に焼き付ける（上の addComment の Why not を参照）。
    var t = Object.assign({}, target, { file: currentFile(), raw: isRawView() });
    buildPopover(t.anchorEl, '', function(body) { addComment(t, body); }, t);
  }
  function openEditPopover(anchorEl, c) {
    buildPopover(anchorEl, c.body, function(body) { updateComment(c.id, body); }, c);
  }

  // ── ホバープレビュー（モード外でも確認できる浮遊パネル） ──────
  var preview = null;
  function showPreview(anchorEl, list) {
    hidePreview();
    var box = document.createElement('div');
    box.className = 'md-cmt-preview';
    list.forEach(function(c) {
      var row = document.createElement('div');
      row.className = 'md-cmt-preview-item';
      row.textContent = c.body;
      box.appendChild(row);
    });
    document.body.appendChild(box);
    var rect = host.rectOf(anchorEl);
    var x = Math.min(rect.left, window.innerWidth - box.offsetWidth - 8);
    var y = rect.bottom + 4;
    if (y + box.offsetHeight > window.innerHeight - 8) y = Math.max(8, rect.top - box.offsetHeight - 4);
    box.style.left = Math.max(8, x) + 'px';
    box.style.top = y + 'px';
    preview = box;
  }
  function hidePreview() {
    if (preview) { preview.remove(); preview = null; }
  }

  // ── パネル（右下フロート） ────────────────────────────────────
  var panel = null;

  function ensurePanel() {
    if (panel) return panel;
    panel = document.createElement('div');
    panel.className = 'md-cmt-panel';
    panel.id = 'md-cmt-panel';
    // diff/raw トグルと同じ右下スタックへ入れ、下から詰めて並ぶ（隙間を作らない）。
    var stack = (window.MdCommon && MdCommon.cornerStack) ? MdCommon.cornerStack() : document.body;
    stack.appendChild(panel);
    return panel;
  }

  function renderPanel() {
    if (window.MdToc && MdToc.setCommentsCount) MdToc.setCommentsCount(comments.length);
    renderCorner();
    renderSide();
  }

  // 右下コーナーはモード外の「💬 N」ピル（一覧への入口）だけを出す。モード中の
  // 一覧はサイドバー（コメントタブ）側が持つ。本文のブロック右上バッジは別途
  // redraw が出しているので、両方で「コメントあり」が分かる。
  function renderCorner() {
    var p = ensurePanel();
    p.innerHTML = '';
    var n = comments.length;
    if (mode || n === 0) { p.style.display = 'none'; return; }
    p.style.display = '';
    var pill = document.createElement('button');
    pill.type = 'button';
    pill.className = 'md-cmt-pill';
    pill.textContent = '💬 ' + n;
    pill.title = 'コメント ' + n + ' 件（クリックで一覧）';
    pill.addEventListener('click', function() { setMode(true); });
    p.appendChild(pill);
  }

  // ── サイドバー（コメントタブ）への一覧描画 ────────────────────
  var sideEl = null;     // タブの中身。MdToc.mountComments でパネル内に常駐する
  var sideItems = [];    // 一覧項目とコメントの対応（in-view/巡回ハイライト用）

  function ensureSide() {
    if (sideEl) return sideEl;
    if (!(window.MdToc && MdToc.mountComments)) return null;
    sideEl = document.createElement('div');
    sideEl.className = 'md-cmt-side';
    // Outline タブ/×/⌘T によるモード終了の要求は setMode に集約する
    // （実際のタブ切替は setMode が openComments/closeComments を呼び返す）。
    MdToc.mountComments({
      contentEl: sideEl,
      onExit: function() { setMode(false); }
    });
    return sideEl;
  }

  function renderSide() {
    var side = ensureSide();
    if (!side) return;
    side.innerHTML = '';
    sideItems = [];
    var n = comments.length;

    // キー操作の常設ヒント（ヘルプを開かなくても要点が分かるように）。掴む行が無い
    // 表示なら件数より先に「ここには付けられない」を出す——嘘のキー案内を残さない。
    var hint = document.createElement('div');
    hint.className = 'md-cmt-hint';
    hint.textContent = (host && host.reason()) || ((n === 0)
      ? 'j / k で移動、Enter でコメント（Shift+j/k で複数行）。クリック・ドラッグでも可'
      : 'n / p 巡回 · e 編集 · x 削除 · X 全消去 · y 全部コピー · ? 全キー');
    side.appendChild(hint);

    // 一覧は file→行順（n/p の巡回順・全部コピーの出力順と同じ）。巡回が一覧を
    // 上から下へ歩くようにする。
    var listEl = document.createElement('div');
    listEl.className = 'md-cmt-list';
    sortedComments().forEach(function(c) {
      var item = document.createElement('div');
      item.className = 'md-cmt-item';
      item.title = 'クリックで ' + locLabel(c) + (c.raw ? '（raw 表示）' : '') + ' へ移動';
      // 項目クリックでコメント先（file:line）へジャンプ（folder は別ファイルも開く）。
      // 巡回対象（reviewId）もそこへ移す＝クリック後の e / x / n / p がそこから続く。
      item.addEventListener('click', function() {
        reviewId = c.id;
        gotoComment(c);
        updateSideHighlights();
      });

      var loc = document.createElement('div');
      loc.className = 'md-cmt-loc';
      loc.textContent = locLabel(c);
      // raw で付けたコメントは行単位。プレビューで付けたもの（段落単位）と着地先が
      // 変わるので、一覧でも見分けられるようにする。
      if (c.raw) {
        var tag = document.createElement('span');
        tag.className = 'md-cmt-tag';
        tag.textContent = 'raw';
        loc.appendChild(tag);
      }
      item.appendChild(loc);

      var bodyEl = document.createElement('div');
      bodyEl.className = 'md-cmt-body';
      bodyEl.textContent = c.body;
      item.appendChild(bodyEl);

      var row = document.createElement('div');
      row.className = 'md-cmt-item-actions';
      var edit = document.createElement('button');
      edit.type = 'button';
      edit.className = 'md-cmt-link';
      edit.textContent = '編集';
      edit.addEventListener('click', function(e) {
        e.stopPropagation();  // 項目クリック（ジャンプ）を発火させない
        var anchor = startUnitOf(c);
        if (c.file === currentFile() && anchor) {
          anchor.scrollIntoView({ block: 'center' });
          openEditPopover(anchor, c);
        } else {
          openEditPopover(null, c);
        }
      });
      var del = document.createElement('button');
      del.type = 'button';
      del.className = 'md-cmt-link md-cmt-link-danger';
      del.textContent = '削除';
      del.addEventListener('click', function(e) { e.stopPropagation(); deleteComment(c.id); });
      row.appendChild(edit);
      row.appendChild(del);
      item.appendChild(row);

      // 一覧項目にホバー → 本文の該当ユニットをハイライト。
      item.addEventListener('mouseenter', function() {
        if (c.file !== currentFile() || !inCurrentView(c)) return;
        var u = startUnitOf(c);
        if (u) host.paint(u, 'flash', true);
      });
      item.addEventListener('mouseleave', function() {
        if (host) host.clearPaint('flash');
      });

      listEl.appendChild(item);
      sideItems.push({ c: c, el: item });
    });
    side.appendChild(listEl);

    // フッタ: 全部コピー / 全消去。
    var foot = document.createElement('div');
    foot.className = 'md-cmt-panel-foot';
    var copy = document.createElement('button');
    copy.type = 'button';
    copy.className = 'md-cmt-btn md-cmt-btn-primary';
    copy.textContent = '全部コピー';
    copy.disabled = n === 0;
    copy.addEventListener('click', function() { copyAll(copy); });
    var clear = document.createElement('button');
    clear.type = 'button';
    clear.className = 'md-cmt-btn';
    clear.textContent = '全消去';
    clear.disabled = n === 0;
    clear.addEventListener('click', function() { if (n) clearAll(); });
    foot.appendChild(clear);
    foot.appendChild(copy);
    side.appendChild(foot);

    updateSideHighlights();
  }

  // サイドバー一覧のハイライト。inview（アンカーが画面内・複数可・薄）と review
  // （n/p の巡回対象・1 件・強）は役割を分ける——前者はスクロールで受動的に変わり、
  // 後者は n/p と一覧クリックでだけ動く（「再生中の曲」と「見えてる曲」の関係）。
  function updateSideHighlights() {
    if (!sideItems.length) return;
    var root = rootEl();
    var file = currentFile();
    var vh = window.innerHeight;
    sideItems.forEach(function(it) {
      var c = it.c;
      var vis = false;
      if (root && c.file === file && c.startLine) {
        // 錨の解決は redraw で済んでいる。ここはスクロールのたびに走るので、
        // ユニットの走査（raw では数千件）をやり直さない。
        var units = markEls[c.id] || [];
        for (var i = 0; i < units.length && !vis; i++) {
          var r = host.rectOf(units[i]);
          vis = r.bottom > 0 && r.top < vh;
        }
      }
      it.el.classList.toggle('inview', vis);
      it.el.classList.toggle('review', c.id === reviewId);
    });
  }

  // ハイライト同期の rAF スロットル。reviewId を動かす各所（kbMove / ホバー /
  // ドラッグ掴み直し）とスクロール/リサイズ（onViewportChange）から呼ぶ。
  var hlTick = false;
  function scheduleHl() {
    if (hlTick || !sideItems.length) return;
    hlTick = true;
    requestAnimationFrame(function() { hlTick = false; updateSideHighlights(); });
  }

  // file:line ラベル。行が取れなければ file のみ、レンジなら :start-end。
  // `abs` はクリップボードへ畳むとき。貼り先（人 / エージェント）は md を開いている
  // フォルダを知らないので、そこだけは識別子（絶対パス）のまま出す。
  // 画面のパネルは幅が狭く、隣のツリーが root 相対で並んでいるので表示名で出す。
  // パイプ入力はコピーでも表示名（`--title` か `stdin.md`）にする（#68）。一時ファイルの
  // 絶対パスは窓が閉じれば消えるし、送り手はその存在を知らないので、貼り先で読めない。
  function locLabel(c, abs) {
    var id = c.file || '';
    var f = id ? (abs && !MdCommon.isStdinId(id) ? id : MdCommon.idToDisplay(id)) : '(no file)';
    if (!c.startLine) return f;
    if (c.endLine && c.endLine !== c.startLine) return f + ':' + c.startLine + '-' + c.endLine;
    return f + ':' + c.startLine;
  }

  // ── コピー（クリップボードへ 1 枚に畳む） ─────────────────────
  // file → 開始位置 の並び順。コピーと n/p ジャンプで共通に使う。同じ行のコメントは
  // その行で前にある要素のものが先。
  function byFileLine(a, b) {
    if (a.file !== b.file) return a.file < b.file ? -1 : 1;
    return cmpPos(rangeStart(a), rangeStart(b));
  }
  function sortedComments() { return comments.slice().sort(byFileLine); }

  function formatAll() {
    // 追加順ではなく file → 開始行 でソートしてから畳む。行き来しても・複数ファイルを
    // 跨いでも、貼り先（人 / Claude Code）で順序が予測可能になる。
    var sorted = sortedComments();
    return sorted.map(function(c) {
      var head = '- ' + locLabel(c, true);
      // 空行は '>' だけにする（'> ' の行末空白を貼り先に持ち込まない）。
      var quoteLines = (c.quote || '').split('\n').map(function(l) { return l ? '> ' + l : '>'; }).join('\n');
      // 引用の直後に空行を 1 行。これが無いと続くコメントが blockquote に飲まれる。
      var block = head + '\n' + quoteLines + '\n\n' + (c.body || '').trim();
      return block;
    }).join('\n\n');
  }

  // btn を渡すとボタン文言でフィードバック、渡さない（キーボードの y）とトーストで返す。
  function copyAll(btn) {
    if (!comments.length) { if (!btn) toast('コメントはまだありません'); return; }
    var text = formatAll();
    var done, fail;
    if (btn) {
      var orig = btn.textContent;
      var flash = function(msg) {
        btn.textContent = msg;
        setTimeout(function() { btn.textContent = orig; }, 1200);
      };
      done = function() { flash('コピーしました'); };
      fail = function() { flash('コピー失敗'); };
    } else {
      done = function() { toast('全部コピーしました'); };
      fail = function() { toast('コピーに失敗しました'); };
    }
    MdCommon.copyText(text, done, fail);
  }

  // ── 「+」ハンドル（モード中、ホバー中ユニットの左に出す） ─────
  var handle = null;
  function ensureHandle() {
    if (handle) return handle;
    handle = document.createElement('div');
    handle.className = 'md-cmt-handle';
    handle.textContent = '+';
    handle.addEventListener('mousedown', function(e) {
      e.preventDefault();
      e.stopPropagation();
      if (handleUnit) {
        var t = computeTarget(handleUnit, handleUnit);
        openNewPopover(t);
      }
    });
    document.body.appendChild(handle);
    return handle;
  }
  function moveHandle(u) {
    handleUnit = u;
    if (!u) { if (handle) handle.style.display = 'none'; return; }
    var h = ensureHandle();
    var rect = host.rectOf(u);
    h.style.display = 'flex';
    h.style.top = (rect.top + 2) + 'px';
    h.style.left = Math.max(2, rect.left - 26) + 'px';
  }
  function hideHandle() { handleUnit = null; if (handle) handle.style.display = 'none'; }

  // ── レンジ選択のハイライト ────────────────────────────────────
  function clearSelecting() {
    if (host) host.clearPaint('selecting', 'anchor');
  }
  // 範囲全体を塗り、掴んだ側の端（anchor）に印を付ける。動かしている端（moving）には
  // 別途カーソル枠が付くので、両端が同じユニットの時は印を出さない（同じ要素に
  // .md-cmt-anchor と .md-cmt-kbcursor が乗ると後勝ちで枠が破線に化ける）。
  function paintRange(units, anchor, moving) {
    unitsInRange(units, rangeOf(anchor, moving)).forEach(function(u) { host.paint(u, 'selecting', true); });
    if (anchor && anchor !== moving) host.paint(anchor, 'anchor', true);
  }
  function setSelecting(u1, u2) {
    // ドラッグでも「動かしている端」に枠を出し、キーボードのレンジと同じ見え方にする。
    // landKbCursor は clearSelecting を含むので、塗る前に呼ぶ。reviewId を落とすのは
    // kbMove / ホバーと同じ理由（掴み直したら e/x の対象もそこへ移す）。
    if (u2 !== kbCursor) { reviewId = null; scheduleHl(); landKbCursor(u2); }
    clearSelecting();
    // ドラッグ中は開始時スナップショット(dragUnits)を使い、mousemove ごとの全走査を避ける。
    var units = dragUnits || allUnits(rootEl());
    paintRange(units, u1, u2);
  }

  // ── キーボード操作（マウス無しでコメント） ───────────────────
  // モード中、ユニット・カーソルを j/k・↑/↓ で移動し、Enter でコメント。
  // Shift+j/k で複数ユニットのレンジを伸縮する。keyscroll.js とは「モード中の j/k」を
  // 譲ってもらうことで排他する（keymap.js の when が MdComment.isMode / canAnchor 参照）。
  var kbCursor = null;  // 現在のユニット（カーソル）
  var kbAnchor = null;  // レンジ選択のアンカー
  // モード中の j/k・Shift+j/k は毎キー全走査になりやすいので、ユニット配列をキャッシュする。
  // 本文が入れ替わる（redraw / reanchor / mode 切替）ときに null にして作り直す。
  var kbUnitsCache = null;
  function kbUnits() {
    if (!kbUnitsCache) kbUnitsCache = allUnits(rootEl());
    return kbUnitsCache;
  }
  function invalidateKbUnits() { kbUnitsCache = null; }

  function clearKb() {
    if (host) host.clearPaint('kbcursor');
    kbCursor = null;
    kbAnchor = null;
    invalidateKbUnits();
    clearSelecting();
  }

  function setKbCursor(u, extend) {
    if (!u) return;
    if (kbCursor) host.paint(kbCursor, 'kbcursor', false);
    if (!extend) { kbAnchor = u; clearSelecting(); }
    else if (!kbAnchor) { kbAnchor = kbCursor || u; }
    kbCursor = u;
    host.paint(u, 'kbcursor', true);
    u.scrollIntoView({ block: 'nearest' });
    if (extend) {
      clearSelecting();
      paintRange(kbUnits(), kbAnchor, u);
    }
  }

  // n/p ジャンプの着地点にカーソルも移す（e/x の対象を視覚的な現在地と一致させる）。
  // 追加スクロールはしない（landOn 側で済んでいる）。
  function landKbCursor(u) {
    if (!u) return;
    if (kbCursor) host.paint(kbCursor, 'kbcursor', false);
    kbCursor = u;
    kbAnchor = u;
    clearSelecting();
    host.paint(u, 'kbcursor', true);
  }

  // モードに入った時、最初に見えているユニットへカーソルを置く（即フィードバック）。
  function initKbCursor() {
    var units = kbUnits();
    if (!units.length) return;
    // ビューポート上端より下にある最初のユニットを選ぶ（見えている所から始める）。
    var pick = units[0];
    for (var i = 0; i < units.length; i++) {
      if (host.rectOf(units[i]).bottom > 0) { pick = units[i]; break; }
    }
    setKbCursor(pick, false);
  }

  function kbMove(delta, extend) {
    // カーソルを手で動かしたら n/p の巡回ポインタは無効化（e/x はカーソル位置の
    // コメントを対象にする）。
    reviewId = null;
    scheduleHl();
    var units = kbUnits();
    if (!units.length) return;
    var i = kbCursor ? units.indexOf(kbCursor) : -1;
    if (i === -1) { setKbCursor(units[delta < 0 ? units.length - 1 : 0], false); return; }
    var ni = Math.max(0, Math.min(units.length - 1, i + delta));
    setKbCursor(units[ni], extend);
  }

  function kbCommit() {
    if (!kbCursor) { initKbCursor(); return; }
    var target = computeTarget(kbAnchor || kbCursor, kbCursor);
    clearSelecting();
    kbAnchor = kbCursor;  // レンジは畳む
    openNewPopover(target);
  }

  // ── 埋め込みの出し入れに伴うスクロール補正 ────────────────────
  // 埋め込みの挿入/除去で本文の高さが変わる。基準ユニット（キーボード・カーソル、
  // 無ければ画面内の最初のユニット）の画面上の位置を DOM 変更の前後で合わせて、
  // 見ていた場所が飛ばないようにする。
  function anchorScroll(fn) {
    var root = rootEl();
    // `isConnected` ではなく contains（redraw の立て直しと同じ理由）。
    var ref = (root && kbCursor && root.contains(kbCursor)) ? kbCursor : null;
    if (!ref && root) {
      var units = allUnits(root);
      for (var i = 0; i < units.length; i++) {
        if (host.rectOf(units[i]).bottom > 0) { ref = units[i]; break; }
      }
    }
    if (!ref) { fn(); return; }
    var before = host.rectOf(ref).top;
    fn();
    if (!root.contains(ref)) return;
    host.scrollBy(host.rectOf(ref).top - before);
  }

  // ── モード切替 ────────────────────────────────────────────────
  function toggleMode() { setMode(!mode); }
  function setMode(on) {
    if (mode === on) return;
    mode = on;
    document.body.classList.toggle('md-cmt-mode', mode);
    // 本文側の合図（カーソル・選択の抑止）は相手ごとに出し方が違う。body の class は
    // ここに残す——あれは親のシェル全体の見た目で、host に属さない。
    if (host) host.setMode(mode);
    if (!mode) {
      hideHandle();
      clearSelecting();
      clearKb();
      // ドラッグ押下中にモードを抜けた場合、離した時に幽霊ポップオーバーが開かないよう
      // 選択状態を確実にリセットする。
      dragging = false;
      dragStartUnit = null;
      dragEndUnit = null;
      dragUnits = null;
      // サイドバーを今の表示に合わせて戻す（⌘T/×起点なら toc.js 側の指定が優先）。
      if (window.MdToc && MdToc.closeComments) MdToc.closeComments();
      // 埋め込みが抜けて本文が縮むぶんはスクロール補正しつつ貼り直す。
      anchorScroll(redraw);
    } else {
      // 行ユニットは wrapSourceLines が本文の差し替え時に作るので、ここで作るものは無い。
      // 先にサイドバー（コメントタブ）を開いてガター分のリフローを済ませてから
      // 埋め込みを差し込む（redraw が入れて、伸びるぶんはスクロール補正。見えている
      // ユニットへのキーボード・カーソルも redraw 内の initKbCursor が置く）。
      if (window.MdToc && MdToc.openComments) { ensureSide(); MdToc.openComments(); }
      anchorScroll(redraw);
    }
  }

  // ── イベント配線 ──────────────────────────────────────────────
  // 直近のマウス座標。本文が動いただけの mousemove（マウスは止まったまま）を見分ける。
  var lastMouseX = null;
  var lastMouseY = null;
  var wired = false;
  // コメント UI 自身。モード中でもクリックはそのまま通す。
  var CMT_UI_SEL = '.md-cmt-popover, .md-cmt-panel, .md-cmt-handle, .md-cmt-badge, .md-cmt-embed';
  // 本文の中に置かれた「読むための UI」。ユニット（[data-src-line]）の子なので closest
  // では本文と区別できず、素通しにするとコピーや折りたたみのつもりがコメント付与になる。
  // モード中もコメントではなく本来の動作を通す。
  var BODY_UI_SEL = '.copy-btn, .code-embed-expand, .code-embed-fold';
  function hits(t, sel) { return !!(t && t.closest && t.closest(sel)); }
  function wireOnce() {
    if (wired) return;
    wired = true;

    // ポインタ操作は host 経由で受ける。ev は親ビューポート座標に均してあり、最寄りの
    // 行ユニット（ev.unit）と本文の上か（ev.inBody）も host が引く。
    //
    // 両方の相手に張る。本文がどちらかは pickHost が選ぶが、リスナは張り直さない
    // ——iframe の中のイベントは親の document に届かず、その逆も無いので、鳴るのは
    // いま本文になっている側だけになる。
    var pointer = {
      // モード中の選択（クリック=1 ユニット / ドラッグ=レンジ）。
      down: function(ev) {
        if (!mode) return;
        if (ev.button !== 0) return;   // 右/中クリックは選択に使わない（右クリックはメニューへ）
        if (hits(ev.target, CMT_UI_SEL) || hits(ev.target, BODY_UI_SEL)) return;
        if (!ev.inBody || !ev.unit) return;
        ev.preventDefault();
        dragging = true;
        dragStartUnit = ev.unit;
        dragEndUnit = ev.unit;
        dragUnits = allUnits(rootEl());   // 以降の mousemove はこのスナップショットで範囲判定
        setSelecting(ev.unit, ev.unit);
      },

      // モード中は本文クリックのデフォルト遷移（リンク/アンカー）を止め、コメント付与と
      // ナビゲーションの二重発火を防ぐ。バッジ/パネル/ポップオーバーのクリックは通す。
      // host が capture で受けるのでボタン自身の click リスナーにも届かない——Copy ボタンや
      // 埋め込みの折りたたみは BODY_UI_SEL で先に抜けて、本来の動作を残す。
      click: function(ev) {
        if (!mode) return;
        if (hits(ev.target, CMT_UI_SEL) || hits(ev.target, BODY_UI_SEL)) return;
        if (ev.inBody) { ev.preventDefault(); ev.stopPropagation(); }
      },

      move: function(ev) {
        // 座標の記録はモード外・ドラッグ中も続ける（モードに入った直後の 1 発を
        // 「動いていない」と誤判定しないため）。
        var moved = (ev.x !== lastMouseX || ev.y !== lastMouseY);
        lastMouseX = ev.x;
        lastMouseY = ev.y;
        if (!mode) return;
        if (dragging) {
          if (ev.unit) { dragEndUnit = ev.unit; setSelecting(dragStartUnit, ev.unit); }
          return;
        }
        // マウスが止まっていても mousemove は飛んでくる——本文がスクロールしたときや、
        // 「+」の出現などでカーソルの下の要素が変わったときに、同じ座標で 1 発届く。
        // これを「マウスに持ち替えた」と見なすと巡回対象（reviewId）とカーソルを奪われ、
        // n/p のあと少し待ってから押すと巡回位置が飛ぶ。座標が前回と同じなら本当には
        // 動いていないので、下の「持ち替え」だけを飛ばす（moved で分岐）。
        //
        // ここで「+」を消してはいけない: 消す → カーソル下の要素が変わる → また同じ座標の
        // mousemove が来る → 出す…… を繰り返してハンドルがちらつく。位置の付け直しは
        // 座標が同じなら結果も同じなので、そのまま通してよい。その結果、本文がスクロール
        // した直後だけ「+」とカーソルが別の行を指すことがあるが、次に本当にマウスを
        // 動かせば揃う——ちらつきと引き換えに許容する。
        // ハンドル自体の上ではそのまま維持（消すとクリックできなくなる）。
        if (handle && handle.contains(ev.target)) return;
        // ハンドル追従（ポップオーバー/パネル上では出さない）。
        if (hits(ev.target, '.md-cmt-popover, .md-cmt-panel, .md-cmt-embed')) { hideHandle(); return; }
        // Shift+j/k で掴んでいるレンジは、マウスの微動で消さない。この間は代わりに「+」を
        // 出さないことで、指し示すものをレンジの枠だけに保つ。
        if (kbCursor && kbAnchor && kbAnchor !== kbCursor) { hideHandle(); return; }
        var hu = ev.inBody ? ev.unit : null;
        // マウスに持ち替えたらキーボード・カーソルもホバー先へ寄せ、「+」と枠が別の行を
        // 指したまま並ぶのを防ぐ（j/k を再開する時もそこから続く）。setKbCursor ではなく
        // landKbCursor を使うのは、scrollIntoView でマウス移動中にビューが揺れないため。
        // reviewId を落とすのは kbMove と同じ理由（カーソルを手で動かしたら e/x の対象は
        // n/p の巡回対象ではなくカーソル位置にする）。landKbCursor 側では落とせない
        // ——n/p 自身が reviewId を立てた直後に landOn 経由で呼ぶため。
        if (moved && hu && hu !== kbCursor) { reviewId = null; scheduleHl(); landKbCursor(hu); }
        moveHandle(hu);
      },

      up: function(ev) {
        if (!dragging) return;
        dragging = false;
        // 埋め込みの上で離すとユニットは見つからない（入れ子なら外側のユニットに化ける）。
        // その場合はドラッグ中に最後に塗った端（dragEndUnit）へ倒し、画面で見えていた
        // 選択範囲のままコメントを開く。
        var u = (!hits(ev.target, '.md-cmt-embed') && ev.unit) || dragEndUnit || dragStartUnit;
        clearSelecting();
        var target = computeTarget(dragStartUnit, u);
        dragStartUnit = null;
        dragEndUnit = null;
        dragUnits = null;
        openNewPopover(target);
      },

      // ホバープレビュー（モード内外どちらでも）。コメントが載っている行の上で表示。
      // 「塗られている class」ではなく「その行に載っているコメント」で判定する
      // ——FrameHost は他人の DOM に class を付けないので、class を見ていると
      // html 表示でだけ出なくなる。結果は同じ（塗りはコメントの派生物）。
      over: function(ev) {
        if (mode || dragging) return;
        if (hits(ev.target, '.md-cmt-panel, .md-cmt-preview')) return;
        // 💬 バッジは本文の中とは限らない——ソース表示では行番号のセル（行の外）、
        // html では親のオーバーレイに載る。指している行を自分で持っているので、
        // 「本文の上か」を問う前に見る（後ろに置くと html でだけプレビューが出ない）。
        var badge = ev.target.closest && ev.target.closest('.md-cmt-badge');
        var u = (badge && badge.__mdUnit) || (ev.inBody ? ev.unit : null);
        if (!u) return;
        // レンジコメントは 2 行目以降のユニットにも色帯が付くので、ホバー行を範囲に
        // 含む全コメントを出す（バッジの束ね先＝先頭行のユニットだけを見ると 2 行目以降で出ない）。
        var list = commentsCoveringUnit(u);
        // コメントの無いユニットへ移ったら閉じる。`out` は「ユニットの外へ出たか」しか
        // 見ないので、ここで閉じないと隙間なく並ぶ行（raw ビュー・リスト）を渡り歩く間
        // 前のプレビューが残り続ける。
        if (list.length) showPreview(u, list);
        else hidePreview();
      },

      out: function(ev) {
        if (!preview) return;
        var to = ev.relatedTarget;
        if (to && (to.closest && (to.closest('.md-cmt-preview') || to.closest('[data-src-line]')))) return;
        hidePreview();
      }
    };
    domHost.onPointer(pointer);
    frameHost.onPointer(pointer);

    // Esc の受け手は MdCommon が一括で持つ。ポップオーバー（入力中）はいちばん前面、
    // コメントモード自体はいちばん後ろ——この優先順位のおかげで「入力を取消 → もう一度
    // Esc でモードを抜ける」が 1 回ずつ順に効く。
    // モードは本文の素キーを止めない（d/u/Space のページ送りはモード中も使う）ので
    // blocksKeys:false にする。
    if (window.MdCommon && MdCommon.registerOverlay) {
      MdCommon.registerOverlay({
        id: 'md-cmt-popover',
        isOpen: function() { return !!popover; },
        close: closePopover,
        priority: 50,
        // 書きかけを転送で捨てない。付ける先は開いた時点で焼き付けてあるので、
        // 裏でファイルが変わっても保存先はずれない（addComment の Why not）。
        keepOnOpen: true
      });
      MdCommon.registerOverlay({
        id: 'md-cmt-mode',
        isOpen: function() { return mode; },
        close: function() { setMode(false); },
        priority: 10,
        blocksKeys: false,
        // 転送（#31）でも解除しない。画面を覆わない「モード」で、ツリークリックでも
        // ⌘P でも解除されないのに転送だけ解除すると、入口ごとに挙動が割れる。
        keepOnOpen: true
      });
    }

    // キーの割り当て・効く文脈（入力欄 / オーバーレイ / ツリーフォーカスの除外）は
    // keymap.js の表が持つ。ここはモード中の各キーの実処理だけ。
    if (window.MdKeymap) {
      MdKeymap.on('comment-toggle', toggleMode);
      MdKeymap.on('comment-mode', function(e) {
        // キーに持ち替えた合図。ホバーの「+」を畳んで、指し示すものをカーソルの枠 1 つに
        // 保つ（次にマウスを動かせば mousemove 側で戻る）。
        hideHandle();
        switch (e.key) {
          case 'j': case 'J': case 'ArrowDown': kbMove(1, e.shiftKey); return;
          case 'k': case 'K': case 'ArrowUp': kbMove(-1, e.shiftKey); return;
          case 'Enter': kbCommit(); return;
          // n / p: 付けたコメントを巡回してジャンプ（別ファイルも自動で開く）。
          case 'n': jumpToComment(1); return;
          case 'p': jumpToComment(-1); return;
          case 'e': editCurrent(); return;
          // 削除は x / Delete のみ。Backspace は「戻る/文字消し」の筋反射で誤爆しやすい
          // ので割り当てない。
          case 'x': case 'Delete': deleteCurrent(); return;
          // X: 全消去。Shift は j→J（レンジ）・g→G（末尾）と同じ「同じ操作を大きく」の
          // 意味で、x（1 件）に対する全件をここに置く。
          case 'X': deleteAll(); return;
          // y: 全部コピー（パネルのボタンと同じ。トーストで結果を返す）。
          case 'y': copyAll(null); return;
          default: return;
        }
      });
    }

    // ビューポート変化: ポップオーバーはアンカーへ追従（入力中の内容を失わない）、
    // ハンドル/プレビューは畳む。folder のスクロール主体は #preview-pane なので、
    // capture でスクロールを拾って window/preview-pane 双方に効かせる。
    function onViewportChange() {
      if (popover && popoverAnchor) positionPopover(popover, popoverAnchor);
      hidePreview();
      hideHandle();
      // スクロール/リサイズで in-view ハイライトを追従させる（rAF スロットル）。
      if (mode) scheduleHl();
    }
    // スクロール・リサイズも host 経由。iframe の中のスクロールは親の document には
    // 届かないので、直に張ると html 表示でポップオーバーが本文に付いてこない。
    domHost.onViewportChange(onViewportChange);
    frameHost.onViewportChange(onViewportChange);
  }

  // ── 公開 API ──────────────────────────────────────────────────
  // opts: { getContainer:()=>el, getFile:()=>id }
  function init(o) {
    opts = o;
    domHost = MdCommentHost.dom({ getContainer: o.getContainer });
    frameHost = MdCommentHost.frame({
      getContainer: o.getContainer,
      // iframe の中身は本文より遅れて届く。届いてから塗り直さないと、錨はあるのに
      // 「付けられない」案内が出たままになる。
      onReady: function() { reanchor(); }
    });
    host = domHost;
    wireOnce();
    redraw();
  }

  window.MdComment = {
    init: init,
    // 本文が差し替わるたびに `MdCommon.hydrate` から呼ばれる（ホットリロードだけでは
    // ない）。マーカーの貼り直しに加えて、入力欄が的のファイルから離れたかどうかも
    // ここで見るので、**ファイル切替で呼ばれることが機能の前提**になっている。
    reanchor: reanchor,
    toggle: toggleMode,   // 右クリックメニュー等から
    open: function() { setMode(true); },
    // 転送（`folder.js` の `MdOpenFiles`）が「書いている最中か」を見るのに使う。
    // 書いている間は表示を奪わず、タブに載せるだけにする。
    isPopoverOpen: function() { return !!popover; },
    // keymap.js の when が参照する。isMode は一覧の巡回キー（n / p / e / x / y）用で、
    // 錨れない表示でも効かせたいのでモードの有無だけを見る。canAnchor は
    // j / k / Enter 用で、錨れる行が無ければスクロール側へ譲る。
    isMode: function() { return mode; },
    canAnchor: canAnchor
  };
})();
