// TagEditor フロントエンド（ビルド不要の素の JavaScript）。
//
// Tauri v2 のグローバル API（withGlobalTauri=true）を用いて Rust コマンドを
// 呼び出す。npm ビルドや外部フレームワークを使わず、OS の WebView 上で直接
// 動作させることで軽量化する（要件 16）。
//
// 本ファイルが担う画面（タスク 21.1）:
// - フォルダ選択（要件 1.3）
// - サムネイル一覧とサイズ変更（要件 1.3, 1.4）
// - 拡大プレビュー（要件 1.5）
// - タグ編集領域と保存（要件 2.5）
// - 画像なし / フォルダ読取不可のメッセージ表示（要件 1.7, 1.8）
// - 保存成功 / 失敗表示（要件 2.5）

const { invoke, convertFileSrc } = window.__TAURI__.core;
const dialog = window.__TAURI__.dialog;
// 進捗イベント購読に使用（推論/バッチパネル、要件 16.7, 17.6）。
const tauriEvent = window.__TAURI__.event;

// ---- DOM 参照 ----
const els = {
  selectFolder: document.getElementById("select-folder"),
  folderPath: document.getElementById("folder-path"),
  thumbSize: document.getElementById("thumb-size"),
  thumbSizeValue: document.getElementById("thumb-size-value"),
  status: document.getElementById("status-bar"),
  grid: document.getElementById("thumb-grid"),
  preview: document.getElementById("preview"),
  previewEmpty: document.getElementById("preview-empty"),
  tagText: document.getElementById("tag-text"),
  currentImage: document.getElementById("current-image"),
  saveTags: document.getElementById("save-tags"),
  saveStatus: document.getElementById("save-status"),
};

// ---- アプリ状態 ----
const state = {
  folder: null,
  // 現在フォルダの ImageEntry 一覧。
  items: [],
  // 選択中 Image_File の絶対パス。
  selectedPath: null,
  // 選択モード（true でサムネイルにチェックボックスを表示、タスク 21.2）。
  selectMode: false,
  // 一括操作/推論の対象として選択された Image_File 絶対パスの集合。
  picked: new Set(),
  // capabilities（起動時に取得、要件 13.2, 16.6）。
  capabilities: { windows_only: false },
  // 進行中の推論 operation_id とイベント購読解除関数（キャンセル用）。
  inferOperationId: null,
  inferUnlisten: null,
  // カタログ一覧（list_catalog の CatalogListing を保持）。
  // variants: VariantPresence[]（{ variant: ModelVariant, present: bool }）
  // excluded: ModelVariant[]（必須フィールド欠落で除外、要件 1.4）
  // model_dir_present: Model_Dir が存在するか（要件 3.5）
  models: { variants: [], excluded: [], model_dir_present: false },
  // 進行中のバリアントダウンロード operation_id（variant_id をキーに保持）。
  downloadOps: {},
  // 検出済み孤立キャプションのパス一覧（承認削除用）。
  orphans: [],
  // 直近バッチ推論の Tag_Overview（inference://complete で受信、要件 11.1）。
  // { adopted: TagStat[], discarded: TagStat[] } または null。
  overview: null,
  // Tag_Overview の検索絞り込み後の表示（overview_search の戻り、要件 11.3）。
  // null なら overview を全件表示する。
  overviewFiltered: null,
  // Tag_Overview で選択中のタグ名の集合（クリックでトグル）。keep/exclude 送出は
  // 表示中ではなく「選択中」のタグを対象にする（要件 11.4, 11.5）。
  overviewSelected: new Set(),
  // 直近バッチ推論の対象 Image_File パス列（再推論で同一バッチへ再適用、要件 11.6）。
  lastInferTargets: [],
  // 直近バッチ推論の completion イベント購読解除関数。
  completeUnlisten: null,
};

// ---- ユーティリティ ----

/** 上部の状態メッセージを表示する（error=true でエラー配色）。空文字で非表示。 */
function setStatus(message, isError = false) {
  els.status.textContent = message || "";
  els.status.classList.toggle("show", !!message);
  els.status.classList.toggle("error", !!isError && !!message);
}

/** 保存結果メッセージを表示する（要件 2.5）。 */
function setSaveStatus(message, kind) {
  els.saveStatus.textContent = message || "";
  els.saveStatus.classList.remove("ok", "err");
  if (kind) els.saveStatus.classList.add(kind);
}

/**
 * Rust から返る PNG バイト列（Vec<u8> → JSON 配列）を data URL へ変換する。
 * placeholder（生成失敗）時は空配列が返るため null を返す。
 */
function pngBytesToDataUrl(bytes) {
  if (!bytes || bytes.length === 0) return null;
  // 大きい配列でもスタック超過しないようチャンクで文字列化する。
  let binary = "";
  const chunk = 0x8000;
  const arr = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
  for (let i = 0; i < arr.length; i += chunk) {
    binary += String.fromCharCode.apply(null, arr.subarray(i, i + chunk));
  }
  return "data:image/png;base64," + btoa(binary);
}

/** エラーオブジェクト（AppError DTO or 文字列）を人間可読なメッセージへ整形する。 */
function formatError(err) {
  if (err == null) return "不明なエラー";
  if (typeof err === "string") return err;
  // AppError は { kind, message, path? } 形状で返る。
  if (err.message) return err.message;
  try {
    return JSON.stringify(err);
  } catch {
    return String(err);
  }
}

// ---- サムネイルサイズ（要件 1.4: 64〜512 にクランプ） ----

/** 現在のスライダ値を CSS 変数へ反映し、表示ラベルを更新する。 */
function applyThumbSize() {
  const size = Number(els.thumbSize.value);
  els.thumbSizeValue.textContent = String(size);
  els.grid.style.setProperty("--thumb", size + "px");
  return size;
}

// ---- フォルダ選択と一覧読み込み ----

els.selectFolder.addEventListener("click", async () => {
  try {
    const selected = await dialog.open({
      directory: true,
      multiple: false,
      title: "画像フォルダを選択",
    });
    if (!selected) return; // キャンセル
    await loadFolder(selected);
  } catch (err) {
    setStatus("フォルダ選択に失敗: " + formatError(err), true);
  }
});

/**
 * 指定フォルダの画像を列挙して一覧を描画する。
 * 読取不可はエラーメッセージ（要件 1.8）、空は「画像なし」メッセージ（要件 1.7）。
 */
async function loadFolder(folder) {
  state.folder = folder;
  state.selectedPath = null;
  state.picked.clear();
  updateSelectCount();
  els.folderPath.textContent = folder;
  els.folderPath.title = folder;
  clearDetail();
  els.grid.innerHTML = "";
  setStatus("読み込み中…");

  let listing;
  try {
    listing = await invoke("list_images", { folder });
  } catch (err) {
    // フォルダ読取不可（要件 1.8）。
    setStatus("フォルダを読み取れません: " + formatError(err), true);
    state.items = [];
    return;
  }

  state.items = listing.items || [];

  if (state.items.length === 0) {
    // 画像なし（要件 1.7）。
    setStatus("このフォルダに対応画像がありません", false);
    return;
  }

  let msg = state.items.length + " 件の画像";
  if (listing.truncated) {
    msg += `（全 ${listing.total} 件中、先頭 ${state.items.length} 件を表示）`;
  }
  setStatus(msg, false);

  renderGrid();
}

/** サムネイルグリッドを構築し、各要素へサムネイルを非同期ロードする。 */
function renderGrid() {
  const size = applyThumbSize();
  els.grid.innerHTML = "";

  for (const item of state.items) {
    const cell = document.createElement("div");
    cell.className = "thumb";
    cell.dataset.path = item.path;
    if (state.picked.has(item.path)) cell.classList.add("picked");

    // 選択モード用チェックボックス（body.select-mode 時のみ表示、タスク 21.2）。
    const pick = document.createElement("input");
    pick.type = "checkbox";
    pick.className = "pick";
    pick.checked = state.picked.has(item.path);
    pick.title = "一括操作/推論の対象に含める";
    pick.addEventListener("click", (ev) => ev.stopPropagation());
    pick.addEventListener("change", () => {
      if (pick.checked) state.picked.add(item.path);
      else state.picked.delete(item.path);
      cell.classList.toggle("picked", pick.checked);
      updateSelectCount();
    });
    cell.appendChild(pick);

    const imgHolder = document.createElement("div");
    imgHolder.className = "placeholder";
    imgHolder.textContent = "…";
    cell.appendChild(imgHolder);

    if (item.has_tag_file) {
      const dot = document.createElement("span");
      dot.className = "has-tag";
      dot.title = "タグあり";
      cell.appendChild(dot);
    }

    const name = document.createElement("div");
    name.className = "name";
    name.textContent = item.file_name;
    name.title = item.file_name;
    cell.appendChild(name);

    cell.addEventListener("click", () => selectImage(item.path, cell));
    els.grid.appendChild(cell);

    // サムネイルを非同期ロード（1 件失敗しても他へ波及しない、要件 1.6）。
    loadThumbnail(item.path, cell, size);
  }
}

/**
 * 単一サムネイルを取得して差し込む。失敗時は代替表示のまま残す（要件 1.6）。
 * サムネイルは軽量転送経路（要件 2.10, 2.11, 2.12）を用い、Rust 側がキャッシュへ
 * 書き出したファイルパスを `convertFileSrc`（asset protocol）経由で `<img src>`
 * に直接割り当てる（JSON 数値配列・手動 Base64 化は経ない）。
 */
async function loadThumbnail(path, cell, size) {
  try {
    const result = await invoke("get_thumbnail_path", { path, size });
    const holder = cell.querySelector(".placeholder, img");
    if (!holder) return;
    if (!result.placeholder) {
      const img = document.createElement("img");
      img.src = convertFileSrc(result.path);
      img.alt = "";
      holder.replaceWith(img);
    } else {
      holder.textContent = "表示不可";
    }
  } catch {
    const holder = cell.querySelector(".placeholder, img");
    if (holder && holder.classList.contains("placeholder")) {
      holder.textContent = "表示不可";
    }
  }
}

// ---- 画像選択: プレビュー（要件 1.5）とタグ読み込み ----

async function selectImage(path, cell) {
  state.selectedPath = path;

  // 選択ハイライト。
  for (const el of els.grid.querySelectorAll(".thumb.selected")) {
    el.classList.remove("selected");
  }
  if (cell) cell.classList.add("selected");

  setSaveStatus("");
  els.currentImage.textContent = path;
  els.currentImage.title = path;

  // プレビューとタグを並行取得。
  loadPreview(path);
  loadTags(path);
}

/**
 * 拡大プレビューを取得して表示する（要件 1.5）。
 * 軽量転送経路（要件 2.10, 2.11, 2.12）を用い、`convertFileSrc` でファイル
 * パスを直接 `<img src>` に割り当てる（JSON 数値配列・手動 Base64 化は経ない）。
 */
async function loadPreview(path) {
  els.preview.classList.remove("show");
  els.previewEmpty.textContent = "プレビューを読み込み中…";
  els.previewEmpty.style.display = "block";
  try {
    const result = await invoke("get_preview_path", { path });
    if (!result.placeholder) {
      els.preview.src = convertFileSrc(result.path);
      els.preview.classList.add("show");
      els.previewEmpty.style.display = "none";
    } else {
      els.preview.classList.remove("show");
      els.previewEmpty.textContent = "この画像はプレビューできません";
      els.previewEmpty.style.display = "block";
    }
  } catch (err) {
    els.preview.classList.remove("show");
    els.previewEmpty.textContent = "プレビュー取得に失敗: " + formatError(err);
    els.previewEmpty.style.display = "block";
  }
}

/** 選択画像に対応する Tag_File を読み込み、編集領域へ載せる（要件 2.1）。 */
async function loadTags(path) {
  els.tagText.disabled = true;
  els.saveTags.disabled = true;
  els.tagText.value = "読み込み中…";
  try {
    const result = await invoke("read_tag_file", { imagePath: path });
    els.tagText.value = result.content || "";
    els.tagText.disabled = false;
    els.saveTags.disabled = false;
    els.tagText.placeholder = result.exists
      ? ""
      : "Tag_File はまだありません。保存すると新規作成されます";
  } catch (err) {
    els.tagText.value = "";
    els.tagText.disabled = true;
    els.saveTags.disabled = true;
    setSaveStatus("タグ読み込みに失敗: " + formatError(err), "err");
  }
}

/** 編集内容を Tag_File へ書き込む。成功/失敗を表示する（要件 2.5）。 */
els.saveTags.addEventListener("click", async () => {
  if (!state.selectedPath) return;
  const content = els.tagText.value;
  els.saveTags.disabled = true;
  setSaveStatus("保存中…");
  try {
    await invoke("write_tag_file", {
      imagePath: state.selectedPath,
      content,
    });
    setSaveStatus("保存しました", "ok");
    // タグ有無ドットを更新（このパスのセルに反映）。
    markTagPresence(state.selectedPath, content.trim().length > 0);
  } catch (err) {
    // 失敗時、元ファイルは Rust 側で保持される（要件 2.6）。
    setSaveStatus("保存に失敗: " + formatError(err), "err");
  } finally {
    els.saveTags.disabled = false;
  }
});

/** 指定パスのサムネイルセルのタグ有無インジケータを更新する。 */
function markTagPresence(path, hasTag) {
  const cell = els.grid.querySelector(`.thumb[data-path="${cssEscape(path)}"]`);
  if (!cell) return;
  let dot = cell.querySelector(".has-tag");
  if (hasTag && !dot) {
    dot = document.createElement("span");
    dot.className = "has-tag";
    dot.title = "タグあり";
    cell.appendChild(dot);
  } else if (!hasTag && dot) {
    dot.remove();
  }
}

/** 属性セレクタ用に最小限のエスケープを行う（パスに含まれる \ " をエスケープ）。 */
function cssEscape(value) {
  return value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

/** プレビュー・タグ編集領域を初期状態へ戻す。 */
function clearDetail() {
  state.selectedPath = null;
  els.preview.classList.remove("show");
  els.preview.removeAttribute("src");
  els.previewEmpty.textContent = "画像を選択するとプレビューが表示される";
  els.previewEmpty.style.display = "block";
  els.currentImage.textContent = "";
  els.tagText.value = "";
  els.tagText.disabled = true;
  els.saveTags.disabled = true;
  setSaveStatus("");
}

// ---- サイズスライダ ----

els.thumbSize.addEventListener("input", () => {
  const size = applyThumbSize();
  // グリッド上のサムネイル画像の表示サイズは CSS 変数で追随する。
  // 高解像度化のため一定閾を跨いだら再取得する余地はあるが、
  // ここでは CSS スケールで軽量に追随する（再列挙は行わない）。
  void size;
});

// 初期化。
applyThumbSize();
clearDetail();
setStatus("フォルダを選択してください");

// ===========================================================================
// タスク 21.2: 各操作パネルの結線
//
// 既存の一覧/プレビュー/タグ編集基盤（上記）へ追加する形で、下部の操作パネル
// （タブ切替）を配線する。すべて window.__TAURI__ 経由で登録済み Rust コマンド
// （src-tauri/src/app.rs run() の invoke_handler）を呼び出す。結果は
// OperationReport 形式（succeeded/conflicted/skipped + messages）を一貫して表示。
// ===========================================================================

// ---- 追加 DOM 参照 ----
const ops = {
  // 選択モード（toolbar）
  selectMode: document.getElementById("select-mode"),
  selectAll: document.getElementById("select-all"),
  selectNone: document.getElementById("select-none"),
  selectCount: document.getElementById("select-count"),

  // 一括操作
  bulkTags: document.getElementById("bulk-tags"),
  bulkAdd: document.getElementById("bulk-add"),
  bulkRemove: document.getElementById("bulk-remove"),
  bulkDedup: document.getElementById("bulk-dedup"),
  bulkResult: document.getElementById("bulk-result"),
  bulkTargetHint: document.getElementById("bulk-target-hint"),

  // 集計/フィルタ
  aggRun: document.getElementById("agg-run"),
  aggSummary: document.getElementById("agg-summary"),
  aggResult: document.getElementById("agg-result"),
  filterInclude: document.getElementById("filter-include"),
  filterExclude: document.getElementById("filter-exclude"),
  filterRun: document.getElementById("filter-run"),
  filterClear: document.getElementById("filter-clear"),
  filterResult: document.getElementById("filter-result"),

  // 仕訳
  sortOp: document.getElementById("sort-op"),
  sortSource: document.getElementById("sort-source"),
  sortSourcePick: document.getElementById("sort-source-pick"),
  sortDest: document.getElementById("sort-dest"),
  sortDestPick: document.getElementById("sort-dest-pick"),
  sortRun: document.getElementById("sort-run"),
  sortResult: document.getElementById("sort-result"),

  // サイズ振分
  sizeSource: document.getElementById("size-source"),
  sizeSourcePick: document.getElementById("size-source-pick"),
  sizeThreshold: document.getElementById("size-threshold"),
  sizeDest: document.getElementById("size-dest"),
  sizeDestPick: document.getElementById("size-dest-pick"),
  sizeRun: document.getElementById("size-run"),
  sizeResult: document.getElementById("size-result"),

  // タグ振分
  tagsortSource: document.getElementById("tagsort-source"),
  tagsortSourcePick: document.getElementById("tagsort-source-pick"),
  tagsortJudge: document.getElementById("tagsort-judge"),
  tagsortContains: document.getElementById("tagsort-contains"),
  tagsortContainsPick: document.getElementById("tagsort-contains-pick"),
  tagsortNot: document.getElementById("tagsort-not"),
  tagsortNotPick: document.getElementById("tagsort-not-pick"),
  tagsortRun: document.getElementById("tagsort-run"),
  tagsortResult: document.getElementById("tagsort-result"),

  // 改名/連番/正規化
  renamePattern: document.getElementById("rename-pattern"),
  renameReplacement: document.getElementById("rename-replacement"),
  renameNumberingOn: document.getElementById("rename-numbering-on"),
  renameNumStart: document.getElementById("rename-num-start"),
  renameNumWidth: document.getElementById("rename-num-width"),
  renameRun: document.getElementById("rename-run"),
  renameResult: document.getElementById("rename-result"),
  normalizeRun: document.getElementById("normalize-run"),
  normalizeResult: document.getElementById("normalize-result"),

  // 孤立削除
  orphanFind: document.getElementById("orphan-find"),
  orphanSummary: document.getElementById("orphan-summary"),
  orphanList: document.getElementById("orphan-list"),
  orphanDelete: document.getElementById("orphan-delete"),
  orphanResult: document.getElementById("orphan-result"),

  // 推論/バッチ
  inferThreshold: document.getElementById("infer-threshold"),
  inferThresholdValue: document.getElementById("infer-threshold-value"),
  // Tag_Filter 入力（タスク 17.1、要件 9.1/9.7）。confidence_threshold は
  // inferThreshold を流用するため専用要素は持たない。
  filterKeepTags: document.getElementById("filter-keep-tags"),
  filterExcludeRules: document.getElementById("filter-exclude-rules"),
  filterReplaceRules: document.getElementById("filter-replace-rules"),
  filterAdditional: document.getElementById("filter-additional"),
  filterFraction: document.getElementById("filter-fraction"),
  filterFractionValue: document.getElementById("filter-fraction-value"),
  inferBatch: document.getElementById("infer-batch"),
  inferModel: document.getElementById("infer-model"),
  inferSettingsSave: document.getElementById("infer-settings-save"),
  inferSettingsLoad: document.getElementById("infer-settings-load"),
  inferNormalizeBooru: document.getElementById("infer-normalize-booru"),
  inferNormalizeRun: document.getElementById("infer-normalize-run"),
  inferRun: document.getElementById("infer-run"),
  inferCancel: document.getElementById("infer-cancel"),
  inferProgress: document.getElementById("infer-progress"),
  inferProgressText: document.getElementById("infer-progress-text"),
  inferResult: document.getElementById("infer-result"),
  inferTargetHint: document.getElementById("infer-target-hint"),

  // Tag_Overview（バッチ後タグ一覧、要件 11.1〜11.6、タスク 18.1）
  overviewPanel: document.getElementById("overview-panel"),
  overviewSearch: document.getElementById("overview-search"),
  overviewKeep: document.getElementById("overview-keep"),
  overviewExclude: document.getElementById("overview-exclude"),
  overviewReplace: document.getElementById("overview-replace"),
  overviewRerun: document.getElementById("overview-rerun"),
  overviewAdopted: document.getElementById("overview-adopted"),
  overviewDiscarded: document.getElementById("overview-discarded"),
  overviewAdoptedCount: document.getElementById("overview-adopted-count"),
  overviewDiscardedCount: document.getElementById("overview-discarded-count"),
  overviewSelectedCount: document.getElementById("overview-selected-count"),
  overviewResult: document.getElementById("overview-result"),

  // モデル管理（カタログ一覧・存在状態・DL）
  modelRefresh: document.getElementById("model-refresh"),
  modelDirNote: document.getElementById("model-dir-note"),
  modelDirPath: document.getElementById("model-dir-path"),
  modelCatalog: document.getElementById("model-catalog"),
  modelExcluded: document.getElementById("model-excluded"),
  modelResult: document.getElementById("model-result"),

  // Windows 限定
  windowsTab: document.querySelector('.ops-tab[data-tab="windows"]'),
  symlinkTarget: document.getElementById("symlink-target"),
  symlinkPath: document.getElementById("symlink-path"),
  symlinkRun: document.getElementById("symlink-run"),
  symlinkResult: document.getElementById("symlink-result"),
  convertPath: document.getElementById("convert-path"),
  convertDirection: document.getElementById("convert-direction"),
  convertRun: document.getElementById("convert-run"),
  convertResult: document.getElementById("convert-result"),
};

// ---- 共通ユーティリティ ----

/** カンマ区切り文字列を、トリム済み・空要素除去したタグ配列へ変換する。 */
function parseTagList(raw) {
  return (raw || "")
    .split(",")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

/**
 * OperationReport（succeeded/conflicted/skipped/messages）を結果領域へ描画する。
 * すべての操作パネルで一貫した表示にするための共通ヘルパ。
 */
function renderReport(el, report) {
  el.classList.remove("err");
  el.innerHTML = "";
  const counts = document.createElement("div");
  counts.className = "counts";
  counts.textContent = `成功 ${report.succeeded} / 衝突 ${report.conflicted} / スキップ ${report.skipped}`;
  el.appendChild(counts);
  if (report.messages && report.messages.length > 0) {
    const ul = document.createElement("ul");
    ul.className = "messages";
    for (const m of report.messages) {
      const li = document.createElement("li");
      li.textContent = m;
      ul.appendChild(li);
    }
    el.appendChild(ul);
  }
}

/** 結果領域へエラーメッセージを表示する（既存 formatError を利用）。 */
function renderError(el, err) {
  el.classList.add("err");
  el.textContent = "エラー: " + formatError(err);
}

/** 結果領域へ単純なテキスト（成功系）を表示する。 */
function renderText(el, text, ok = false) {
  el.classList.remove("err");
  el.classList.toggle("ok", !!ok);
  el.textContent = text;
}

/** フォルダ選択ダイアログを開き、選択パスを入力欄へ入れる（未選択は無視）。 */
async function pickFolderInto(input) {
  try {
    const selected = await dialog.open({ directory: true, multiple: false });
    if (selected) input.value = selected;
  } catch (err) {
    setStatus("フォルダ選択に失敗: " + formatError(err), true);
  }
}

/**
 * 一括操作/推論の対象 Image_File パス列を返す（要件 3.1 の対象選択）。
 * 選択モード ON なら選択中の画像のみ、OFF なら一覧の全画像を対象にする
 * （対象ラジオボタンは廃止し、画面上部の選択モードの状態から自動的に決まる）。
 */
function resolveTargets() {
  if (state.selectMode) {
    // 選択集合のうち、現在の一覧に含まれるものだけを対象にする。
    const listed = new Set(state.items.map((i) => i.path));
    return [...state.picked].filter((p) => listed.has(p));
  }
  return state.items.map((i) => i.path);
}

/** 選択件数表示と全選択/解除ボタンの活性を更新する。 */
function updateSelectCount() {
  const n = state.picked.size;
  ops.selectCount.textContent = n > 0 ? `選択 ${n} 件` : "";
  const hasItems = state.items.length > 0;
  ops.selectAll.disabled = !hasItems || !state.selectMode;
  ops.selectNone.disabled = n === 0;
  // 一括操作/推論の対象は選択モードの状態が自動的に決める（ラジオボタンは廃止）。
  const targetHint = state.selectMode
    ? `選択モード中: 選択した ${n} 件が対象`
    : `選択モードOFF: 一覧全件（${state.items.length} 件）が対象`;
  if (ops.bulkTargetHint) ops.bulkTargetHint.textContent = targetHint;
  if (ops.inferTargetHint) ops.inferTargetHint.textContent = targetHint;
}

// ---- 選択モード ----

ops.selectMode.addEventListener("change", () => {
  state.selectMode = ops.selectMode.checked;
  document.body.classList.toggle("select-mode", state.selectMode);
  updateSelectCount();
});

ops.selectAll.addEventListener("click", () => {
  for (const item of state.items) state.picked.add(item.path);
  syncPickCheckboxes();
  updateSelectCount();
});

ops.selectNone.addEventListener("click", () => {
  state.picked.clear();
  syncPickCheckboxes();
  updateSelectCount();
});

/** グリッド上のチェックボックスと picked 集合の表示を同期する。 */
function syncPickCheckboxes() {
  for (const cell of els.grid.querySelectorAll(".thumb")) {
    const path = cell.dataset.path;
    const on = state.picked.has(path);
    const cb = cell.querySelector(".pick");
    if (cb) cb.checked = on;
    cell.classList.toggle("picked", on);
  }
}

// ---- タブ切替 ----

for (const tab of document.querySelectorAll(".ops-tab")) {
  tab.addEventListener("click", () => {
    const name = tab.dataset.tab;
    for (const t of document.querySelectorAll(".ops-tab")) {
      t.classList.toggle("active", t === tab);
    }
    for (const p of document.querySelectorAll(".ops-panel")) {
      p.classList.toggle("active", p.dataset.panel === name);
    }
  });
}

// ---- 一括操作（要件 3.1, 3.3, 3.4） ----

async function runBulk(command, needTags) {
  const targets = resolveTargets();
  if (targets.length === 0) {
    renderText(
      ops.bulkResult,
      state.selectMode
        ? "対象の画像がありません（選択モード中は選択した画像が対象。0件選択中）"
        : "対象の画像がありません（フォルダ未選択）"
    );
    return;
  }
  const args = { targets };
  if (needTags) {
    const tags = parseTagList(ops.bulkTags.value);
    if (tags.length === 0) {
      renderText(ops.bulkResult, "タグを入力してください");
      return;
    }
    args.tags = tags;
  }
  try {
    const report = await invoke(command, args);
    renderReport(ops.bulkResult, report);
    // タグ変更後、現在選択中の画像なら編集領域を再読込。
    if (state.selectedPath && targets.includes(state.selectedPath)) {
      loadTags(state.selectedPath);
    }
  } catch (err) {
    renderError(ops.bulkResult, err);
  }
}

ops.bulkAdd.addEventListener("click", () => runBulk("bulk_add_tags", true));
ops.bulkRemove.addEventListener("click", () => runBulk("bulk_remove_tags", true));
ops.bulkDedup.addEventListener("click", () => runBulk("dedup_tags", false));

// ---- 集計/フィルタ（要件 6.1〜6.8） ----

ops.aggRun.addEventListener("click", async () => {
  if (!state.folder) {
    renderText(ops.aggResult, "先にフォルダを選択してください");
    return;
  }
  ops.aggResult.classList.remove("err");
  ops.aggResult.textContent = "集計中…";
  try {
    const agg = await invoke("aggregate_tags", { folder: state.folder });
    ops.aggSummary.textContent =
      `${agg.tags.length} 種類のタグ` +
      (agg.unreadable > 0 ? `（読込失敗 ${agg.unreadable} 件を除外）` : "");
    ops.aggResult.innerHTML = "";
    if (agg.tags.length === 0) {
      ops.aggResult.textContent = "有効なタグがありません";
      return;
    }
    const table = document.createElement("table");
    for (const tc of agg.tags) {
      const tr = document.createElement("tr");
      const td1 = document.createElement("td");
      td1.textContent = tc.tag;
      const td2 = document.createElement("td");
      td2.className = "count";
      td2.textContent = String(tc.count);
      tr.appendChild(td1);
      tr.appendChild(td2);
      table.appendChild(tr);
    }
    ops.aggResult.appendChild(table);
  } catch (err) {
    renderError(ops.aggResult, err);
  }
});

ops.filterRun.addEventListener("click", async () => {
  if (!state.folder) {
    renderText(ops.filterResult, "先にフォルダを選択してください");
    return;
  }
  const include = parseTagList(ops.filterInclude.value);
  const exclude = parseTagList(ops.filterExclude.value);
  try {
    const filtered = await invoke("filter_images", {
      folder: state.folder,
      include,
      exclude,
    });
    // フィルタ結果を一覧グリッドへ反映する（要件 6.5〜6.8）。
    state.items = filtered || [];
    state.picked.clear();
    renderGrid();
    updateSelectCount();
    renderText(
      ops.filterResult,
      `フィルタ結果: ${state.items.length} 件を表示`,
      true
    );
  } catch (err) {
    renderError(ops.filterResult, err);
  }
});

ops.filterClear.addEventListener("click", () => {
  ops.filterInclude.value = "";
  ops.filterExclude.value = "";
  if (state.folder) {
    // フォルダ全件を再読込して一覧を復元する。
    loadFolder(state.folder);
    renderText(ops.filterResult, "フィルタを解除しました");
  }
});

// ---- 仕訳/サイズ/タグ振分（要件 7, 9, 10） ----

ops.sortSourcePick.addEventListener("click", () => pickFolderInto(ops.sortSource));
ops.sortDestPick.addEventListener("click", () => pickFolderInto(ops.sortDest));
ops.sizeSourcePick.addEventListener("click", () => pickFolderInto(ops.sizeSource));
ops.sizeDestPick.addEventListener("click", () => pickFolderInto(ops.sizeDest));
ops.tagsortSourcePick.addEventListener("click", () => pickFolderInto(ops.tagsortSource));
ops.tagsortContainsPick.addEventListener("click", () => pickFolderInto(ops.tagsortContains));
ops.tagsortNotPick.addEventListener("click", () => pickFolderInto(ops.tagsortNot));

ops.sortRun.addEventListener("click", async () => {
  const source = ops.sortSource.value.trim();
  const dest = ops.sortDest.value.trim();
  if (!source || !dest) {
    renderText(ops.sortResult, "source と dest を指定してください");
    return;
  }
  try {
    const report = await invoke("sort_files", {
      op: ops.sortOp.value,
      source,
      dest,
    });
    renderReport(ops.sortResult, report);
  } catch (err) {
    renderError(ops.sortResult, err);
  }
});

ops.sizeRun.addEventListener("click", async () => {
  const source = ops.sizeSource.value.trim();
  const destRoot = ops.sizeDest.value.trim();
  const threshold = Number(ops.sizeThreshold.value);
  if (!source || !destRoot) {
    renderText(ops.sizeResult, "source と dest_root を指定してください");
    return;
  }
  if (!Number.isInteger(threshold) || threshold < 1 || threshold > 100000) {
    renderText(ops.sizeResult, "閾値は 1〜100000 の整数で指定してください");
    return;
  }
  try {
    const report = await invoke("sort_by_size", {
      source,
      threshold,
      destRoot,
    });
    renderReport(ops.sizeResult, report);
  } catch (err) {
    renderError(ops.sizeResult, err);
  }
});

ops.tagsortRun.addEventListener("click", async () => {
  const source = ops.tagsortSource.value.trim();
  const judgeTags = parseTagList(ops.tagsortJudge.value);
  const containsDest = ops.tagsortContains.value.trim();
  const notContainsDest = ops.tagsortNot.value.trim();
  if (!source || !containsDest || !notContainsDest) {
    renderText(ops.tagsortResult, "source と 2つの宛先を指定してください");
    return;
  }
  if (judgeTags.length === 0) {
    renderText(ops.tagsortResult, "判定タグを入力してください");
    return;
  }
  try {
    const report = await invoke("sort_by_tag", {
      source,
      judgeTags,
      containsDest,
      notContainsDest,
    });
    renderReport(ops.tagsortResult, report);
  } catch (err) {
    renderError(ops.tagsortResult, err);
  }
});

// ---- 改名/連番/正規化（要件 4, 8） ----

ops.renameNumberingOn.addEventListener("change", () => {
  const on = ops.renameNumberingOn.checked;
  ops.renameNumStart.disabled = !on;
  ops.renameNumWidth.disabled = !on;
});

ops.renameRun.addEventListener("click", async () => {
  if (!state.folder) {
    renderText(ops.renameResult, "先にフォルダを選択してください");
    return;
  }
  const pattern = ops.renamePattern.value;
  const replacement = ops.renameReplacement.value;
  if (!pattern) {
    renderText(ops.renameResult, "正規表現パターンを入力してください");
    return;
  }
  let numbering = null;
  if (ops.renameNumberingOn.checked) {
    numbering = {
      start: Number(ops.renameNumStart.value) || 0,
      width: Number(ops.renameNumWidth.value) || 1,
    };
  }
  try {
    const report = await invoke("rename_regex", {
      folder: state.folder,
      pattern,
      replacement,
      numbering,
    });
    renderReport(ops.renameResult, report);
    // 改名でファイル名が変わるため一覧を再読込。
    loadFolder(state.folder);
  } catch (err) {
    renderError(ops.renameResult, err);
  }
});

ops.normalizeRun.addEventListener("click", async () => {
  if (!state.folder) {
    renderText(ops.normalizeResult, "先にフォルダを選択してください");
    return;
  }
  try {
    const report = await invoke("normalize_caption_filenames", {
      folder: state.folder,
    });
    renderReport(ops.normalizeResult, report);
  } catch (err) {
    renderError(ops.normalizeResult, err);
  }
});

// ---- 孤立削除（承認一覧、要件 11.1〜11.4） ----

ops.orphanFind.addEventListener("click", async () => {
  if (!state.folder) {
    renderText(ops.orphanList, "先にフォルダを選択してください");
    return;
  }
  ops.orphanResult.textContent = "";
  ops.orphanList.classList.remove("err");
  ops.orphanList.textContent = "検出中…";
  try {
    const orphans = await invoke("find_orphan_captions", {
      folder: state.folder,
    });
    state.orphans = orphans || [];
    ops.orphanSummary.textContent = `${state.orphans.length} 件の孤立キャプション`;
    ops.orphanList.innerHTML = "";
    if (state.orphans.length === 0) {
      ops.orphanList.textContent = "孤立キャプションはありません";
      ops.orphanDelete.disabled = true;
      return;
    }
    // 承認のため一覧を提示する（要件 11.2）。ユーザーが確認してから削除する。
    const ul = document.createElement("ul");
    for (const p of state.orphans) {
      const li = document.createElement("li");
      li.textContent = p;
      ul.appendChild(li);
    }
    ops.orphanList.appendChild(ul);
    ops.orphanDelete.disabled = false;
  } catch (err) {
    renderError(ops.orphanList, err);
    ops.orphanDelete.disabled = true;
  }
});

ops.orphanDelete.addEventListener("click", async () => {
  if (state.orphans.length === 0) return;
  // 承認確認（要件 11.2）。破壊的操作のため明示同意を取る。
  const ok = window.confirm(
    `${state.orphans.length} 件の孤立キャプションを削除します。よろしいですか？`
  );
  if (!ok) return;
  ops.orphanDelete.disabled = true;
  try {
    const result = await invoke("delete_orphan_captions", {
      paths: state.orphans,
    });
    renderText(ops.orphanResult, `削除しました: ${result.deleted} 件`, true);
    // 一覧をクリアして再検出を促す。
    state.orphans = [];
    ops.orphanList.innerHTML = "";
    ops.orphanSummary.textContent = "";
  } catch (err) {
    renderError(ops.orphanResult, err);
    ops.orphanDelete.disabled = false;
  }
});

// ---- 推論/バッチ（進捗・キャンセル・閾値・Batch_Size、要件 16.7, 17.6, 17.7） ----
//
// バッチ推論の起動は #[tauri::command] start_inference（src-tauri/src/commands/
// adapters.rs）へ委譲する。operation_id 発行・進捗購読開始の後に invoke で
// start_inference を呼び、Rust 側がバックグラウンドスレッドで spawn_inference_job
// を起動する（要件 2.1, 2.2, 2.3）。セッション未ロードなど呼び出し自体が失敗
// した場合は renderError で表示し、ボタン活性化/購読解除を行う（要件 2.6）。

ops.inferThreshold.addEventListener("input", () => {
  ops.inferThresholdValue.textContent = Number(ops.inferThreshold.value).toFixed(2);
});

ops.filterFraction.addEventListener("input", () => {
  ops.filterFractionValue.textContent = Number(ops.filterFraction.value).toFixed(2);
});

/**
 * カンマまたは改行区切りの入力を、トリム済み・空要素除去した文字列配列へ変換する
 * （keep/exclude/additional の共通パーサ）。
 */
function parseCommaOrNewlineList(raw) {
  return (raw || "")
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

/**
 * Replace_Rules 入力（1 行 1 対「検索,置換」）を [検索, 置換][] へパースする。
 * 検索が空の行は無視する。置換は空文字を許容する（タグ削除的な置換）。
 * 検索側に「,」を含めたい用途は想定せず、最初の「,」で検索/置換に分割する。
 */
function parseReplaceRules(raw) {
  const rules = [];
  for (const line of (raw || "").split(/\n/)) {
    const trimmed = line.trim();
    if (trimmed.length === 0) continue;
    const idx = trimmed.indexOf(",");
    if (idx < 0) continue; // 「検索,置換」形式でない行は無視。
    const search = trimmed.slice(0, idx).trim();
    const replacement = trimmed.slice(idx + 1).trim();
    if (search.length === 0) continue;
    rules.push([search, replacement]);
  }
  return rules;
}

/**
 * Tag_Filter 入力要素から RawTagFilter DTO を組み立てる（要件 9.1）。
 * confidence_threshold は推論の閾値スライダを流用し、fraction_threshold は
 * 専用スライダの値（0 で非適用、要件 10.3）を用いる。
 */
function buildRawTagFilter() {
  return {
    keep: parseCommaOrNewlineList(ops.filterKeepTags.value),
    exclude: parseCommaOrNewlineList(ops.filterExcludeRules.value),
    replace: parseReplaceRules(ops.filterReplaceRules.value),
    additional: parseCommaOrNewlineList(ops.filterAdditional.value),
    confidence_threshold: Number(ops.inferThreshold.value),
    fraction_threshold: Number(ops.filterFraction.value),
    normalize_booru: ops.inferNormalizeBooru.checked,
  };
}

/** 現在の推論設定入力欄から、フォルダ保存用の設定オブジェクトを組み立てる。 */
function buildInferenceSettings() {
  const batchRaw = ops.inferBatch.value.trim();
  const batchSize = batchRaw === "" ? null : Number(batchRaw);
  return {
    keep_tags: ops.filterKeepTags.value,
    exclude_rules: ops.filterExcludeRules.value,
    replace_rules: ops.filterReplaceRules.value,
    additional_tags: ops.filterAdditional.value,
    fraction_threshold: Number(ops.filterFraction.value),
    confidence_threshold: Number(ops.inferThreshold.value),
    batch_size: Number.isInteger(batchSize) ? batchSize : null,
    model_id: ops.inferModel.value || null,
    normalize_booru: ops.inferNormalizeBooru.checked,
  };
}

/** 保存済みの設定を入力欄へ反映する。モデルは一覧に存在する場合のみ復元する。 */
function applyInferenceSettings(s) {
  ops.filterKeepTags.value = s.keep_tags || "";
  ops.filterExcludeRules.value = s.exclude_rules || "";
  ops.filterReplaceRules.value = s.replace_rules || "";
  ops.filterAdditional.value = s.additional_tags || "";
  ops.filterFraction.value = s.fraction_threshold ?? 0;
  ops.filterFractionValue.textContent = Number(ops.filterFraction.value).toFixed(2);
  ops.inferThreshold.value = s.confidence_threshold ?? 0.35;
  ops.inferThresholdValue.textContent = Number(ops.inferThreshold.value).toFixed(2);
  ops.inferBatch.value = s.batch_size ?? "";
  ops.inferNormalizeBooru.checked = !!s.normalize_booru;
  if (s.model_id && Array.from(ops.inferModel.options).some((o) => o.value === s.model_id)) {
    ops.inferModel.value = s.model_id;
  }
}

ops.inferSettingsSave.addEventListener("click", async () => {
  if (!state.folder) {
    renderText(ops.inferResult, "フォルダ未選択");
    return;
  }
  try {
    await invoke("save_inference_settings", {
      folder: state.folder,
      settings: buildInferenceSettings(),
    });
    renderText(ops.inferResult, "推論設定をフォルダへ保存", true);
  } catch (err) {
    renderError(ops.inferResult, err);
  }
});

ops.inferSettingsLoad.addEventListener("click", async () => {
  if (!state.folder) {
    renderText(ops.inferResult, "フォルダ未選択");
    return;
  }
  try {
    const s = await invoke("load_inference_settings", { folder: state.folder });
    if (!s) {
      renderText(ops.inferResult, "このフォルダに保存済みの推論設定はない");
      return;
    }
    applyInferenceSettings(s);
    renderText(ops.inferResult, "推論設定をフォルダから読込", true);
  } catch (err) {
    renderError(ops.inferResult, err);
  }
});

/** 進捗イベント購読を開始する。既存購読があれば解除してから張り直す。 */
async function startProgressSubscription() {
  await stopProgressSubscription();
  ops.inferProgress.value = 0;
  ops.inferProgressText.textContent = "";
  try {
    state.inferUnlisten = await tauriEvent.listen("inference://progress", (evt) => {
      const p = evt.payload || {};
      // 進行中の operation_id が判明していれば、それ以外は無視する。
      if (state.inferOperationId && p.operation_id !== state.inferOperationId) {
        return;
      }
      const total = p.total || 0;
      const done = p.done || 0;
      ops.inferProgress.max = total > 0 ? total : 100;
      ops.inferProgress.value = done;
      ops.inferProgressText.textContent =
        total > 0 ? `処理済み ${done} / ${total}` : "";
      // 完了したら結果件数を表示し、キャンセルを閉じる。
      if (total > 0 && done >= total) {
        renderText(ops.inferResult, `完了: ${done} / ${total} 件を処理`, true);
        finishInference();
      }
    });
  } catch (err) {
    renderError(ops.inferResult, err);
  }
}

/** 進捗イベント購読を解除する。 */
async function stopProgressSubscription() {
  if (state.inferUnlisten) {
    try {
      state.inferUnlisten();
    } catch {
      /* 解除失敗は無視 */
    }
    state.inferUnlisten = null;
  }
}

/**
 * バッチ推論完了イベント（inference://complete）購読を開始する（要件 11.1）。
 * Rust の start_inference はバックグラウンドスレッドで推論するため戻り値では
 * overview を返せない。完了時に InferBatchResult（overview を含む）を emit する
 * ので、それを購読して Tag_Overview を描画する（タスク 18.1）。
 * 既存購読があれば解除してから張り直す。
 */
async function startCompleteSubscription() {
  await stopCompleteSubscription();
  try {
    state.completeUnlisten = await tauriEvent.listen(
      "inference://complete",
      (evt) => {
        const result = evt.payload || {};
        // overview を state に保持して 2 区分描画する（要件 11.1, 11.2）。
        state.overview = result.overview || { adopted: [], discarded: [] };
        state.overviewFiltered = null;
        // 検索ボックスと選択は新バッチで一旦クリアする。
        ops.overviewSearch.value = "";
        state.overviewSelected.clear();
        renderOverview();
        ops.overviewPanel.hidden = false;
        // 推論デバイス（result.device がある場合のみ追記、要件 3.4）。
        const deviceLabel = deviceLabelText(result.device);
        const deviceText = deviceLabel ? ` / 推論: ${deviceLabel}` : "";
        renderText(
          ops.overviewResult,
          `一覧を更新（採用 ${state.overview.adopted.length} / 不採用 ${state.overview.discarded.length}）${deviceText}`,
          true
        );
        const reasonsTitle = deviceLabel ? deviceReasonsTitle(result.device) : null;
        if (reasonsTitle) ops.overviewResult.title = reasonsTitle;
        else ops.overviewResult.removeAttribute("title");
      }
    );
  } catch (err) {
    renderError(ops.inferResult, err);
  }
}

/** バッチ推論完了イベント購読を解除する。 */
async function stopCompleteSubscription() {
  if (state.completeUnlisten) {
    try {
      state.completeUnlisten();
    } catch {
      /* 解除失敗は無視 */
    }
    state.completeUnlisten = null;
  }
}

/** 推論の後片付け（ボタン活性・購読解除）。 */
function finishInference() {
  ops.inferRun.disabled = false;
  ops.inferCancel.disabled = true;
  state.inferOperationId = null;
  stopProgressSubscription();
}

ops.inferRun.addEventListener("click", async () => {
  const targets = resolveTargets();
  if (targets.length === 0) {
    renderText(
      ops.inferResult,
      state.selectMode
        ? "対象の画像がありません（選択モード中は選択した画像が対象。0件選択中）"
        : "対象の画像がありません（フォルダ未選択）"
    );
    return;
  }
  const threshold = Number(ops.inferThreshold.value);
  const batchRaw = ops.inferBatch.value.trim();
  const batchSize = batchRaw === "" ? null : Number(batchRaw);
  if (batchSize !== null && (!Number.isInteger(batchSize) || batchSize < 1 || batchSize > 64)) {
    renderText(ops.inferResult, "Batch_Size は 1〜64 の整数で指定してください");
    return;
  }
  const modelId = ops.inferModel.value;
  if (!modelId) {
    renderText(ops.inferResult, "先にモデルを選択してください（モデル管理タブ）");
    return;
  }

  // operation_id を払い出し、進捗購読とキャンセルを配線した後に実推論を起動する。
  state.inferOperationId = "infer-" + Date.now();
  // 再推論（要件 11.6）のため、対象バッチを保持する。
  state.lastInferTargets = targets.slice();
  ops.inferRun.disabled = true;
  ops.inferCancel.disabled = false;
  await startProgressSubscription();
  // 完了イベント（overview）購読を開始する（要件 11.1）。
  await startCompleteSubscription();

  renderText(
    ops.inferResult,
    `推論を要求（対象 ${targets.length} 件, 閾値 ${threshold.toFixed(2)}` +
      (batchSize !== null ? `, Batch_Size ${batchSize}` : "") +
      `, モデル ${modelId}）。進捗イベントを購読中。`
  );

  // Rust の start_inference は variant_id + filter（RawTagFilter）を取る
  // （旧 threshold は廃止）。Tag_Filter 入力 UI（keep/exclude/replace/additional/
  // confidence_threshold/fraction_threshold）から RawTagFilter を組み立てる
  // （タスク 17.1、要件 9.1）。confidence_threshold は閾値スライダを流用する。
  const filter = buildRawTagFilter();

  try {
    await invoke("start_inference", {
      variantId: modelId,
      filter,
      imagePaths: targets,
      batchSize,
      operationId: state.inferOperationId,
    });
  } catch (err) {
    // モデル未ロード、または無効な正規表現パターン（InvalidInput、要件 9.7）等で
    // 起動自体が失敗した場合（要件 2.6）。formatError が AppError.message を
    // 表示するため、無効パターンの詳細もそのまま UI に出る。
    renderError(ops.inferResult, err);
    finishInference();
  }
});

// 推論後の後処理: 既存タグファイルへ整形（_ → 半角スペース、括弧エスケープ）のみ適用する。
ops.inferNormalizeRun.addEventListener("click", async () => {
  const targets = resolveTargets();
  if (targets.length === 0) {
    renderText(
      ops.inferResult,
      state.selectMode
        ? "対象の画像がありません（選択モード中は選択した画像が対象。0件選択中）"
        : "対象の画像がありません（フォルダ未選択）"
    );
    return;
  }
  ops.inferNormalizeRun.disabled = true;
  try {
    const report = await invoke("normalize_booru_tags", { targets });
    renderReport(ops.inferResult, report);
    if (state.selectedPath && targets.includes(state.selectedPath)) {
      loadTags(state.selectedPath);
    }
  } catch (err) {
    renderError(ops.inferResult, err);
  } finally {
    ops.inferNormalizeRun.disabled = false;
  }
});

ops.inferCancel.addEventListener("click", async () => {
  if (!state.inferOperationId) return;
  try {
    const requested = await invoke("cancel_operation", {
      operationId: state.inferOperationId,
    });
    renderText(
      ops.inferResult,
      requested
        ? "キャンセルを要求しました"
        : "対象の処理は登録されていません（既に完了/未開始）"
    );
  } catch (err) {
    renderError(ops.inferResult, err);
  } finally {
    finishInference();
    // キャンセル時は完了イベントが来ないため、完了購読も解除する。
    stopCompleteSubscription();
  }
});

// ---- Tag_Overview（バッチ後タグ一覧、要件 11.1〜11.6、タスク 18.1） ----
//
// バッチ推論完了イベント（inference://complete）で受け取った TagOverview を
// 採用/不採用の 2 区分で描画する。検索は overview_search、keep/exclude 送出は
// overview_send_keep / overview_send_exclude、再推論は更新後 filter で同一
// バッチへ start_inference を再実行して完了イベントで一覧を更新する。

/**
 * 現在表示すべき overview（検索絞り込み中なら overviewFiltered、無ければ
 * overview）を返す。overview が無ければ null。
 */
function currentOverview() {
  if (state.overviewFiltered) return state.overviewFiltered;
  return state.overview;
}

/**
 * 1 タグ（TagStat）の行要素を構築する（タグ名＋代表確信度、要件 11.2）。
 * 行はクリックで選択トグルできる。選択中のタグは keep/exclude 送出の対象になる
 * （要件 11.4, 11.5）。
 */
function buildOverviewRow(stat) {
  const row = document.createElement("div");
  row.className = "overview-row";
  row.tabIndex = 0;
  row.setAttribute("role", "button");
  const selected = state.overviewSelected.has(stat.name);
  row.classList.toggle("selected", selected);
  row.setAttribute("aria-pressed", selected ? "true" : "false");
  row.title = "クリックで選択/解除";

  const name = document.createElement("span");
  name.className = "overview-tag-name";
  name.textContent = stat.name;
  const conf = document.createElement("span");
  conf.className = "overview-tag-conf";
  // representative_confidence は 0.0〜1.0。出現画像数も併記する。
  const pct = (Number(stat.representative_confidence) * 100).toFixed(1);
  conf.textContent = `${pct}%（${stat.image_count} 枚）`;
  row.appendChild(name);
  row.appendChild(conf);

  // クリック/Enter/Space で選択をトグルする。
  const toggle = () => toggleOverviewSelection(stat.name, row);
  row.addEventListener("click", toggle);
  row.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" || ev.key === " ") {
      ev.preventDefault();
      toggle();
    }
  });
  return row;
}

/** タグの選択状態をトグルし、行の見た目と選択件数表示を更新する。 */
function toggleOverviewSelection(tagName, row) {
  if (state.overviewSelected.has(tagName)) {
    state.overviewSelected.delete(tagName);
  } else {
    state.overviewSelected.add(tagName);
  }
  const on = state.overviewSelected.has(tagName);
  row.classList.toggle("selected", on);
  row.setAttribute("aria-pressed", on ? "true" : "false");
  updateOverviewSelectionHint();
}

/** 選択中タグの件数を送出ボタン付近へ表示する。 */
function updateOverviewSelectionHint() {
  if (!ops.overviewSelectedCount) return;
  const n = state.overviewSelected.size;
  ops.overviewSelectedCount.textContent = n > 0 ? `選択 ${n} 件` : "";
}

/** 1 区分の一覧をリスト要素へ描画する。空なら「なし」を表示する。 */
function renderOverviewList(el, stats) {
  el.innerHTML = "";
  if (!stats || stats.length === 0) {
    const empty = document.createElement("p");
    empty.className = "inline-note";
    empty.textContent = "なし";
    el.appendChild(empty);
    return;
  }
  for (const stat of stats) {
    el.appendChild(buildOverviewRow(stat));
  }
}

/** Tag_Overview を採用/不採用の 2 区分で描画する（要件 11.1, 11.2）。 */
function renderOverview() {
  const ov = currentOverview();
  const adopted = (ov && ov.adopted) || [];
  const discarded = (ov && ov.discarded) || [];
  // 現在の overview に存在しないタグの選択は落とす（検索絞り込み等で消えた分）。
  const present = new Set(visibleOverviewTagNames());
  for (const name of [...state.overviewSelected]) {
    if (!present.has(name)) state.overviewSelected.delete(name);
  }
  renderOverviewList(ops.overviewAdopted, adopted);
  renderOverviewList(ops.overviewDiscarded, discarded);
  ops.overviewAdoptedCount.textContent = `${adopted.length} 件`;
  ops.overviewDiscardedCount.textContent = `${discarded.length} 件`;
  updateOverviewSelectionHint();
}

/** 現在の overview（検索絞り込み後含む）に含まれる全タグ名を返す。 */
function visibleOverviewTagNames() {
  const ov = currentOverview();
  if (!ov) return [];
  const names = [];
  for (const s of ov.adopted || []) names.push(s.name);
  for (const s of ov.discarded || []) names.push(s.name);
  return names;
}

/**
 * 選択中タグのうち、現在の overview に実在するタグ名を返す。
 * keep/exclude 送出は「選択中のタグ」を対象にする（要件 11.4, 11.5）。
 */
function selectedOverviewTagNames() {
  const visible = new Set(visibleOverviewTagNames());
  return [...state.overviewSelected].filter((name) => visible.has(name));
}

/** 検索入力で overview_search を呼び表示を絞り込む（要件 11.3）。 */
async function applyOverviewSearch() {
  if (!state.overview) return;
  const query = ops.overviewSearch.value;
  if (!query || query.trim().length === 0) {
    // 空クエリは全件表示（overviewFiltered を解除）。
    state.overviewFiltered = null;
    renderOverview();
    return;
  }
  try {
    // design のコマンド境界に従い overview_search へ委譲する（要件 11.3）。
    const filtered = await invoke("overview_search", {
      overview: state.overview,
      query,
    });
    state.overviewFiltered = filtered;
    renderOverview();
  } catch (err) {
    renderError(ops.overviewResult, err);
  }
}

// 検索入力はデバウンスして overview_search を呼ぶ。
let overviewSearchTimer = null;
ops.overviewSearch.addEventListener("input", () => {
  if (overviewSearchTimer) clearTimeout(overviewSearchTimer);
  overviewSearchTimer = setTimeout(applyOverviewSearch, 200);
});

/**
 * 選択中タグを Keep_Tags / Exclude_Rules へ送る（要件 11.4, 11.5）。
 * command（overview_send_keep / overview_send_exclude）に現在の RawTagFilter と
 * 選択中タグを渡し、更新後 filter を Tag_Filter 入力欄（keep/exclude テキスト
 * エリア）へ反映する。これにより次回推論・再推論に一貫して効く。送出後は選択を
 * クリアする。
 */
async function sendSelectedTags(command) {
  const tags = selectedOverviewTagNames();
  if (tags.length === 0) {
    renderText(ops.overviewResult, "送出対象のタグがありません（タグをクリックして選択してください）");
    return;
  }
  const filter = buildRawTagFilter();
  try {
    const updated = await invoke(command, { filter, tags });
    // 更新後の keep / exclude を Tag_Filter 入力欄へ反映する（改行区切り）。
    ops.filterKeepTags.value = (updated.keep || []).join("\n");
    ops.filterExcludeRules.value = (updated.exclude || []).join("\n");
    // 送出済みタグの選択を解除して再描画する。
    state.overviewSelected.clear();
    renderOverview();
    renderText(
      ops.overviewResult,
      `${tags.length} 件のタグを送出しました。更新後フィルタで再推論すると一覧へ反映されます（要件 11.6）`,
      true
    );
  } catch (err) {
    renderError(ops.overviewResult, err);
  }
}

ops.overviewKeep.addEventListener("click", () => sendSelectedTags("overview_send_keep"));
ops.overviewExclude.addEventListener("click", () => sendSelectedTags("overview_send_exclude"));

/**
 * 選択中タグを Replace_Rules 入力欄へ送る。
 *
 * Replace_Rules は「検索,置換」を 1 行 1 対で書く形式（parseReplaceRules 参照）。
 * 選択タグ `foo` は検索側に入れ、置換先は未指定にするため各行を `foo,` の形で
 * 追記する（タグごとにカンマを付ける）。ユーザーは後から置換先を書き足せる。
 * 既存行と同じ検索パターンの重複行は追加しない。送出後は選択をクリアする。
 */
ops.overviewReplace.addEventListener("click", () => {
  const tags = selectedOverviewTagNames();
  if (tags.length === 0) {
    renderText(ops.overviewResult, "送出対象のタグがありません（タグをクリックして選択してください）");
    return;
  }
  // 既存の Replace_Rules 行を保持しつつ、検索側の重複を避けて追記する。
  const existing = ops.filterReplaceRules.value
    .split("\n")
    .map((l) => l.replace(/\r$/, ""));
  // 既存行の検索側（最初の「,」より前）を正規化キーで集合化する。
  const existingSearchKeys = new Set(
    existing
      .map((line) => {
        const idx = line.indexOf(",");
        const search = idx < 0 ? line : line.slice(0, idx);
        return search.trim().toLowerCase();
      })
      .filter((k) => k.length > 0)
  );
  const lines = existing.filter((l) => l.trim().length > 0);
  let added = 0;
  for (const tag of tags) {
    const key = tag.trim().toLowerCase();
    if (key.length === 0 || existingSearchKeys.has(key)) continue;
    existingSearchKeys.add(key);
    // タグごとにカンマを付けて「検索,（置換は空）」の行を追加する。
    lines.push(`${tag},`);
    added++;
  }
  ops.filterReplaceRules.value = lines.join("\n");
  state.overviewSelected.clear();
  renderOverview();
  renderText(
    ops.overviewResult,
    `${added} 件のタグを Replace_Rules へ送出しました（置換先を入力してください）`,
    true
  );
});

/**
 * 更新後フィルタで同一バッチへ再推論する（要件 11.6）。
 *
 * rerun_inference コマンドは各画像の生 Predicted_Tag 列（per_image_predicted）を
 * 要するが、start_inference の結果（InferBatchResult）は overview のみで生 Tag 列を
 * 含まないため、フロントは per_image_predicted を保持できない。よって再推論は
 * 「保持した直近バッチ（lastInferTargets）へ、更新後 filter で start_inference を
 * 再実行する」形で実現する。完了イベント（inference://complete）で更新後の
 * overview が届き一覧が再描画される。これにより Keep/Exclude 送出後の結果が
 * 一覧へ反映される（要件 11.6）。
 */
ops.overviewRerun.addEventListener("click", async () => {
  if (state.lastInferTargets.length === 0) {
    renderText(ops.overviewResult, "再推論する対象バッチがありません（先に推論を実行してください）");
    return;
  }
  const modelId = ops.inferModel.value;
  if (!modelId) {
    renderText(ops.overviewResult, "先にモデルを選択してください（モデル管理タブ）");
    return;
  }
  const batchRaw = ops.inferBatch.value.trim();
  const batchSize = batchRaw === "" ? null : Number(batchRaw);

  state.inferOperationId = "rerun-" + Date.now();
  ops.inferRun.disabled = true;
  ops.inferCancel.disabled = false;
  await startProgressSubscription();
  await startCompleteSubscription();

  const filter = buildRawTagFilter();
  renderText(ops.overviewResult, "更新後フィルタで再推論中…");
  try {
    await invoke("start_inference", {
      variantId: modelId,
      filter,
      imagePaths: state.lastInferTargets,
      batchSize,
      operationId: state.inferOperationId,
    });
  } catch (err) {
    renderError(ops.overviewResult, err);
    finishInference();
    stopCompleteSubscription();
  }
});

// ---- モデル管理（カタログ一覧・存在状態・ダウンロード、要件 1.1, 1.2, 3.1, 3.5, 5.1, 5.3） ----
//
// 固定 Model_Dir 方針（要件 2）に伴い、任意ローカルディレクトリ選択 UI は撤去した。
// Model_Dir は Rust が PathResolver から解決するため base_dir 引数は渡さない。

/** ModelFamily（serde snake_case）を日本語表示へ変換する。 */
function familyLabel(family) {
  if (family === "wd14") return "WD14";
  if (family === "ml_danbooru") return "ML-Danbooru";
  return family || "";
}

/**
 * カタログを取得して Model_Management_Tab へ描画する（要件 1.1, 1.2, 3.1, 3.5）。
 * 推論タブのモデル選択（inferModel）へも全 variant を反映する。
 */
async function refreshModels() {
  ops.modelResult.classList.remove("err");
  ops.modelResult.textContent = "取得中…";
  try {
    // base_dir は Rust が解決するため引数不要（固定 Model_Dir 方針）。
    const listing = await invoke("list_catalog");
    state.models = {
      variants: listing.variants || [],
      excluded: listing.excluded || [],
      model_dir_present: !!listing.model_dir_present,
    };
    renderCatalog();
    populateInferModelSelect();

    // Model_Dir 未作成の旨を表示（要件 3.5）。
    ops.modelDirNote.textContent = state.models.model_dir_present
      ? ""
      : "Model_Dir は未作成（初回ダウンロード時に作成される）";

    // 保存先パスをテキストとして表示する（開くボタンは持たない）。
    try {
      ops.modelDirPath.textContent = await invoke("get_model_dir_path");
    } catch {
      ops.modelDirPath.textContent = "（取得できません）";
    }

    // 除外バリアント（必須フィールド欠落、要件 1.2/1.4）。
    ops.modelExcluded.textContent =
      state.models.excluded.length > 0
        ? `対象外: ${state.models.excluded.map((m) => m.display_name || m.id).join(", ")}`
        : "";

    const presentCount = state.models.variants.filter((vp) => vp.present).length;
    renderText(
      ops.modelResult,
      `カタログ ${state.models.variants.length} 件（取得済み ${presentCount} 件）`,
      true
    );
  } catch (err) {
    renderError(ops.modelResult, err);
  }
}

/**
 * カタログ各バリアントを行として描画する（要件 1.1, 3.1, 5.1）。
 * 各行: 表示名・系統・存在バッジ（Model_Present/Not_Present）・DL ボタン・
 * キャンセルボタン・進捗バー。カタログが空なら登録済みモデルなしを表示（要件 1.2）。
 */
function renderCatalog() {
  ops.modelCatalog.innerHTML = "";
  if (state.models.variants.length === 0) {
    const empty = document.createElement("p");
    empty.className = "inline-note";
    empty.textContent = "登録済みモデルがありません";
    ops.modelCatalog.appendChild(empty);
    return;
  }

  for (const vp of state.models.variants) {
    ops.modelCatalog.appendChild(buildVariantRow(vp));
  }
}

/** 1 バリアント分の行要素を構築する。 */
function buildVariantRow(vp) {
  const variant = vp.variant;
  const row = document.createElement("div");
  row.className = "model-row";
  row.dataset.variantId = variant.id;

  // 表示名 + 系統。
  const info = document.createElement("div");
  info.className = "model-info";
  const name = document.createElement("span");
  name.className = "model-name";
  name.textContent = variant.display_name;
  name.title = variant.id;
  const fam = document.createElement("span");
  fam.className = "model-family";
  fam.textContent = familyLabel(variant.family);
  info.appendChild(name);
  info.appendChild(fam);
  row.appendChild(info);

  // 存在バッジ（要件 3.1）。
  const badge = document.createElement("span");
  badge.className = "model-badge " + (vp.present ? "present" : "not-present");
  badge.textContent = vp.present ? "取得済み" : "未取得";
  row.appendChild(badge);

  // 操作領域（DL / キャンセル）。
  const actions = document.createElement("div");
  actions.className = "model-actions";
  const dlBtn = document.createElement("button");
  dlBtn.type = "button";
  dlBtn.className = "model-download-btn";
  dlBtn.textContent = vp.present ? "再ダウンロード" : "ダウンロード";
  dlBtn.addEventListener("click", () => startVariantDownload(variant.id, row));
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "model-cancel-btn danger";
  cancelBtn.textContent = "キャンセル";
  cancelBtn.disabled = true;
  cancelBtn.addEventListener("click", () => cancelVariantDownload(variant.id));
  actions.appendChild(dlBtn);
  actions.appendChild(cancelBtn);
  row.appendChild(actions);

  // 進捗バー（0〜100%、要件 5.3）。
  const progWrap = document.createElement("div");
  progWrap.className = "model-progress-wrap";
  const prog = document.createElement("progress");
  prog.className = "model-progress";
  prog.max = 100;
  prog.value = 0;
  prog.hidden = true;
  const progText = document.createElement("span");
  progText.className = "model-progress-text inline-note";
  progWrap.appendChild(prog);
  progWrap.appendChild(progText);
  row.appendChild(progWrap);

  return row;
}

/** 推論タブのモデル選択に全 variant を反映する（present 問わず選択可）。 */
function populateInferModelSelect() {
  const select = ops.inferModel;
  const prev = select.value;
  select.innerHTML = "";
  for (const vp of state.models.variants) {
    const v = vp.variant;
    const opt = document.createElement("option");
    opt.value = v.id;
    opt.textContent = vp.present
      ? v.display_name
      : `${v.display_name}（未取得・DL後推論）`;
    select.appendChild(opt);
  }
  // 以前の選択を可能なら維持する。
  if (prev && state.models.variants.some((vp) => vp.variant.id === prev)) {
    select.value = prev;
  }
}

ops.modelRefresh.addEventListener("click", refreshModels);

/**
 * バリアントのダウンロードを開始する（要件 5.1, 5.2, 5.3）。
 * spawn_variant_download（variant_id + operation_id）を呼び、進捗イベント
 * （inference://progress）を operation_id でフィルタして 0〜100% 表示する。
 * 完了検知（done>=total）後は refreshModels で present 状態を更新する（要件 5.5）。
 */
async function startVariantDownload(variantId, row) {
  // 既に進行中なら二重起動しない。
  if (state.downloadOps[variantId]) return;

  const dlBtn = row.querySelector(".model-download-btn");
  const cancelBtn = row.querySelector(".model-cancel-btn");
  const prog = row.querySelector(".model-progress");
  const progText = row.querySelector(".model-progress-text");

  const operationId = "download-" + variantId + "-" + Date.now();

  // 進捗イベント購読（operation_id でフィルタ）。
  let unlisten = null;
  const cleanup = () => {
    if (unlisten) {
      try {
        unlisten();
      } catch {
        /* 解除失敗は無視 */
      }
    }
    delete state.downloadOps[variantId];
    dlBtn.disabled = false;
    cancelBtn.disabled = true;
    prog.hidden = true;
  };

  try {
    unlisten = await tauriEvent.listen("inference://progress", (evt) => {
      const p = evt.payload || {};
      if (p.operation_id !== operationId) return;
      const total = p.total || 0;
      const done = p.done || 0;
      const pct = total > 0 ? Math.round((done / total) * 100) : 0;
      prog.value = pct;
      progText.textContent = `${pct}%`;
      if (total > 0 && done >= total) {
        // 完了検知（要件 5.5）。present 状態を再取得で反映する。
        progText.textContent = "完了";
        cleanup();
        refreshModels();
      }
    });
  } catch (err) {
    renderError(ops.modelResult, err);
    return;
  }

  state.downloadOps[variantId] = { operationId, cleanup };
  dlBtn.disabled = true;
  cancelBtn.disabled = false;
  prog.hidden = false;
  prog.value = 0;
  progText.textContent = "0%";

  try {
    // 別スレッドで spawn し即戻る（要件 5.2）。完了検知は進捗イベントで行う。
    await invoke("spawn_variant_download", { variantId, operationId });
  } catch (err) {
    renderError(ops.modelResult, err);
    cleanup();
  }
}

/** 進行中のバリアントダウンロードをキャンセルする（要件 5.4）。 */
async function cancelVariantDownload(variantId) {
  const entry = state.downloadOps[variantId];
  if (!entry) return;
  try {
    await invoke("cancel_operation", { operationId: entry.operationId });
    renderText(ops.modelResult, "キャンセルを要求しました");
  } catch (err) {
    renderError(ops.modelResult, err);
  } finally {
    entry.cleanup();
    // キャンセル後の存在状態を再取得（部分ファイルは Rust が除去、要件 5.4）。
    refreshModels();
  }
}

// ---- Windows 限定（symlink 作成 + パス変換、要件 13.2, 16.6） ----

ops.symlinkRun.addEventListener("click", async () => {
  const linkTarget = ops.symlinkTarget.value.trim();
  const linkPath = ops.symlinkPath.value.trim();
  if (!linkTarget || !linkPath) {
    renderText(ops.symlinkResult, "リンク元と作成先を指定してください");
    return;
  }
  try {
    await invoke("create_symlink", { linkTarget, linkPath });
    renderText(ops.symlinkResult, "シンボリックリンクを作成しました", true);
  } catch (err) {
    renderError(ops.symlinkResult, err);
  }
});

ops.convertRun.addEventListener("click", async () => {
  const path = ops.convertPath.value.trim();
  if (!path) {
    renderText(ops.convertResult, "変換するパスを入力してください");
    return;
  }
  try {
    const converted = await invoke("convert_path", {
      path,
      direction: ops.convertDirection.value,
    });
    renderText(ops.convertResult, "変換結果: " + converted, true);
  } catch (err) {
    renderError(ops.convertResult, err);
  }
});

// ---- 起動時: capabilities による Windows 限定 UI の表示制御（要件 13.2, 16.6） ----

async function initCapabilities() {
  try {
    const caps = await invoke("capabilities");
    state.capabilities = caps;
    // 非 Windows なら Windows_Only_Feature のタブ/パネルを描画しない（要件 13.2, 16.6）。
    if (!caps.windows_only) {
      if (ops.windowsTab) ops.windowsTab.remove();
      const panel = document.querySelector('.ops-panel[data-panel="windows"]');
      if (panel) panel.remove();
    } else {
      if (ops.windowsTab) ops.windowsTab.hidden = false;
    }
  } catch (err) {
    // 取得失敗時は保守的に Windows 限定 UI を隠す。
    if (ops.windowsTab) ops.windowsTab.remove();
    const panel = document.querySelector('.ops-panel[data-panel="windows"]');
    if (panel) panel.remove();
    setStatus("capabilities 取得に失敗: " + formatError(err), true);
  }
}

// 追加初期化。
updateSelectCount();
initCapabilities();
refreshModels();

// ===========================================================================
// タスク 13.1: アップスケール（Folder_Upscaling）パネルの結線
//
// 入力元（Current_Folder / Input_Folder 排他）・出力先・方式（Scale_By /
// Scale_To 切替表示）・Main/Secondary_Upscaler・Secondary_Rate・実行/キャンセル
// の基本配線を行う（要件 1.1〜1.7, 3.5）。Single Image / アップロード列 / 動画
// 入力は持たない（要件 1.4）。
//
// このタスクでは「パネル DOM の切替表示」と「start_upscale の呼び出し・実行/
// キャンセルボタンの活性制御」までを担う。Upscaler 一覧表示(13.2)・進捗バー
// 更新(13.3)・Operation_Report 表示(13.4)は後続タスクが同じ要素 ID を使って
// 追記する前提で、要素と購読の足場だけ用意する。
//
// Rust コマンド:
// - list_upscalers()  → UpscalerListing（8.3 で select 描画）
// - start_upscale({ request: UpscaleRequest, operationId })  別スレッド起動
// - cancel_operation({ operationId })  既存コマンドを再利用（要件 12.1）
// イベント:
// - upscale://progress（UpscaleProgress: operation_id, done, total, current）
// - upscale://complete（UpscaleReport またはエラー）
// ===========================================================================

const upscaleEls = {
  // 入力元
  sourceCurrent: document.getElementById("upscale-source-current"),
  sourceInput: document.getElementById("upscale-source-input"),
  currentPath: document.getElementById("upscale-current-path"),
  inputFolder: document.getElementById("upscale-input-folder"),
  inputPick: document.getElementById("upscale-input-pick"),
  targetHint: document.getElementById("upscale-target-hint"),

  // 出力先
  outputFolder: document.getElementById("upscale-output-folder"),
  outputPick: document.getElementById("upscale-output-pick"),

  // 方式
  modeBy: document.getElementById("upscale-mode-by"),
  modeTo: document.getElementById("upscale-mode-to"),
  byFields: document.getElementById("upscale-by-fields"),
  toFields: document.getElementById("upscale-to-fields"),
  scale: document.getElementById("upscale-scale"),
  maxSide: document.getElementById("upscale-max-side"),
  targetW: document.getElementById("upscale-target-w"),
  targetH: document.getElementById("upscale-target-h"),
  crop: document.getElementById("upscale-crop"),
  toError: document.getElementById("upscale-to-error"),

  // アップスケーラー
  mainSelect: document.getElementById("upscale-main-select"),
  refresh: document.getElementById("upscale-refresh"),
  secondarySelect: document.getElementById("upscale-secondary-select"),
  secondaryRate: document.getElementById("upscale-secondary-rate"),
  secondaryRateValue: document.getElementById("upscale-secondary-rate-value"),

  // 実行/キャンセル・進捗・結果
  run: document.getElementById("upscale-run"),
  cancel: document.getElementById("upscale-cancel"),
  progress: document.getElementById("upscale-progress"),
  progressText: document.getElementById("upscale-progress-text"),
  result: document.getElementById("upscale-result"),
  report: document.getElementById("upscale-report"),
};

// アップスケール固有の状態（進行中の operation_id と各イベント購読解除）。
const upscaleState = {
  operationId: null,
  completeUnlisten: null,
  // 進捗イベント（upscale://progress）の購読解除関数（13.3）。
  progressUnlisten: null,
  // モデル取得進捗（upscaler://download-progress）の購読解除関数（要件 4.1）。
  downloadUnlisten: null,
  // 最初の upscale://progress を受けたら true。以降は変換進捗表示を優先する。
  convertStarted: false,
  // 復元した Main/Secondary の選択を list_upscalers 取得後に再適用するための控え
  //（13.4、要件 15.7）。{ main, secondary } または null。
  pendingUpscaler: null,
  // 直近の list_upscalers の entries（レポートの devices 表示名の解決用）。
  entries: [],
};

// ---- 入力元の排他切替（要件 1.2, 1.3） ----
//
// Current_Folder 選択時は Input_Folder の入力を無効化し、Input_Folder 選択時は
// Current_Folder を入力元として選べない状態にする（ラジオの排他で担保）。

/** 入力元ラジオの状態に応じて Input_Folder 入力欄の活性と対象ヒントを更新する。 */
function updateUpscaleSource() {
  const useInput = upscaleEls.sourceInput.checked;
  upscaleEls.inputFolder.disabled = !useInput;
  upscaleEls.inputPick.disabled = !useInput;

  // Current_Folder のパス表示（要件 1.2）。
  upscaleEls.currentPath.textContent = state.folder
    ? state.folder
    : "（フォルダ未選択）";

  // 対象ヒント（Current は選択モードで全件/選択集合が決まる。Input は直下全件）。
  if (useInput) {
    const f = upscaleEls.inputFolder.value.trim();
    upscaleEls.targetHint.textContent = f
      ? `Input_Folder 直下の対応画像全件（選択無視）: ${f}`
      : "Input_Folder 直下の対応画像全件（選択無視）。フォルダを指定してください";
  } else if (state.selectMode) {
    const listed = new Set(state.items.map((i) => i.path));
    const n = [...state.picked].filter((p) => listed.has(p)).length;
    upscaleEls.targetHint.textContent = `Current_Folder: 選択モード中の ${n} 件が対象`;
  } else {
    upscaleEls.targetHint.textContent = `Current_Folder: 一覧全件（${state.items.length} 件）が対象`;
  }
}

upscaleEls.sourceCurrent.addEventListener("change", updateUpscaleSource);
upscaleEls.sourceInput.addEventListener("change", updateUpscaleSource);
upscaleEls.inputFolder.addEventListener("input", updateUpscaleSource);
upscaleEls.inputPick.addEventListener("click", async () => {
  await pickFolderInto(upscaleEls.inputFolder);
  updateUpscaleSource();
});
upscaleEls.outputPick.addEventListener("click", () =>
  pickFolderInto(upscaleEls.outputFolder)
);

// ---- 方式の切替表示（Scale_By / Scale_To、要件 1.5, 1.6, 3.5） ----
//
// Scale_By 選択時は倍率・Max_Side_Length を、Scale_To 選択時は目標幅・高さ・
// Crop_To_Fit を表示する。Scale_To では Max_Side_Length を無効化する（要件 3.5）。

/** 方式ラジオの状態に応じて Scale_By / Scale_To の入力行を切り替える。 */
function updateUpscaleMode() {
  const useTo = upscaleEls.modeTo.checked;
  upscaleEls.byFields.hidden = useTo;
  upscaleEls.toFields.hidden = !useTo;
  // Scale_To では Max_Side_Length を無効化する（要件 3.5）。
  upscaleEls.maxSide.disabled = useTo;
  updateScaleToConstraints();
}

// Crop_To_Fit の退避値。幅/高さのどちらかが 0 の間はチェックを外して disabled に
// するが、0 を解除したら「以前のチェック状態」へ戻す方針（ユーザーが選んだ設定を
// 一時的な 0 入力で失わせないため）。disabled 中の送信値は常に false。
let upscaleCropMemo = false;

/** 幅・高さの値から 0 判定と Crop_To_Fit 活性、両方 0 のインラインエラーを更新する。 */
function updateScaleToConstraints() {
  const w = Number(upscaleEls.targetW.value);
  const h = Number(upscaleEls.targetH.value);
  const anyZero = w === 0 || h === 0;
  if (anyZero && !upscaleEls.crop.disabled) {
    upscaleCropMemo = upscaleEls.crop.checked;
    upscaleEls.crop.checked = false;
    upscaleEls.crop.disabled = true;
  } else if (!anyZero && upscaleEls.crop.disabled) {
    upscaleEls.crop.disabled = false;
    upscaleEls.crop.checked = upscaleCropMemo;
  }
  // 両方 0 は実行不可（要件 1.8）。
  const bothZero = w === 0 && h === 0;
  upscaleEls.toError.hidden = !bothZero;
  upscaleEls.toError.textContent = bothZero
    ? "目標幅と目標高さを両方 0 にはできません。どちらかを 64〜8192 で指定してください"
    : "";
}

upscaleEls.targetW.addEventListener("input", updateScaleToConstraints);
upscaleEls.targetH.addEventListener("input", updateScaleToConstraints);
upscaleEls.modeBy.addEventListener("change", updateUpscaleMode);
upscaleEls.modeTo.addEventListener("change", updateUpscaleMode);

// ---- Secondary_Rate スライダ値表示 ----
upscaleEls.secondaryRate.addEventListener("input", () => {
  upscaleEls.secondaryRateValue.textContent = Number(
    upscaleEls.secondaryRate.value
  ).toFixed(2);
});

// ---- 入力元・方式のパネル表示を、上部の選択/フォルダ変更にも追従させる ----
//
// 既存の updateSelectCount は選択モード・選択件数の変化時に呼ばれる。アップスケ
// ールパネルの対象ヒントも同じタイミングで更新したいので、元関数をラップする。
const _origUpdateSelectCount = updateSelectCount;
updateSelectCount = function () {
  _origUpdateSelectCount();
  // アップスケールパネルが未初期化の時間帯でも安全に動くよう存在確認する。
  if (upscaleEls.sourceCurrent) updateUpscaleSource();
};

// ---- UpscaleRequest 組み立て（要件 2, 3, 4, 5, 6, 7） ----

/**
 * 入力元（SourceSelection）を UI から組み立てる。
 * - Input_Folder: { input_folder: { folder } }（選択無視・直下全件、要件 2.3）。
 * - Current_Folder + 選択モード ON: { current_selected: { folder, images } }（要件 2.2）。
 * - Current_Folder + 選択モード OFF: { current_all: { folder, images } }（要件 2.1）。
 * 不備があれば { error } を返す。SourceSelection は Rust の serde 外部タグ表現
 * （snake_case）に合わせる。
 */
function buildUpscaleSource() {
  if (upscaleEls.sourceInput.checked) {
    const folder = upscaleEls.inputFolder.value.trim();
    if (!folder) return { error: "Input_Folder を指定してください" };
    return { source: { input_folder: { folder } } };
  }
  // Current_Folder 経路。上部で開いているフォルダが必要。
  if (!state.folder) {
    return { error: "先に上部でフォルダを選択してください（Current_Folder）" };
  }
  // 対象画像は既存の resolveTargets（選択モードに追従）で解決する（要件 2.1, 2.2）。
  const images = resolveTargets();
  if (images.length === 0) {
    return {
      error: state.selectMode
        ? "対象の画像がありません（選択モード中は選択した画像が対象。0件選択中）"
        : "対象の画像がありません（一覧が空）",
    };
  }
  if (state.selectMode) {
    return { source: { current_selected: { folder: state.folder, images } } };
  }
  return { source: { current_all: { folder: state.folder, images } } };
}

/**
 * アップスケール方式（UpscaleMode）を UI から組み立てる。
 * Rust の serde 外部タグ表現（snake_case）に合わせる。
 * - Scale_By: { scale_by: { scale, max_side_length } }
 * - Scale_To: { scale_to: { target_w, target_h, crop_to_fit } }
 */
function buildUpscaleMode() {
  if (upscaleEls.modeTo.checked) {
    return {
      scale_to: {
        target_w: Number(upscaleEls.targetW.value),
        target_h: Number(upscaleEls.targetH.value),
        // どちらかが 0 の間は Crop_To_Fit を送らない（常に false、要件 3.11）。
        crop_to_fit: upscaleEls.crop.disabled ? false : upscaleEls.crop.checked,
      },
    };
  }
  return {
    scale_by: {
      scale: Number(upscaleEls.scale.value),
      max_side_length: Number(upscaleEls.maxSide.value),
    },
  };
}

/**
 * パネル全体から UpscaleRequest を組み立てる。不備があれば { error } を返す。
 * 詳細な数値範囲・刻みの最終検証は Core の Preflight が担うため、ここでは
 * 必須入力の有無だけを軽く確認する（要件 1.7, 3.7）。
 */
function buildUpscaleRequest() {
  const src = buildUpscaleSource();
  if (src.error) return { error: src.error };

  const outputFolder = upscaleEls.outputFolder.value.trim();
  if (!outputFolder) return { error: "出力フォルダ（Output_Folder）を指定してください" };

  // Scale_To で幅・高さが両方 0 なら実行前にインラインエラーを出す（要件 1.8）。
  if (
    upscaleEls.modeTo.checked &&
    Number(upscaleEls.targetW.value) === 0 &&
    Number(upscaleEls.targetH.value) === 0
  ) {
    updateScaleToConstraints();
    return { error: upscaleEls.toError.textContent };
  }

  const mainUpscaler = upscaleEls.mainSelect.value;
  if (!mainUpscaler) {
    return { error: "Main_Upscaler を選択してください（一覧更新で取得）" };
  }

  const secondaryRaw = upscaleEls.secondarySelect.value;
  const secondaryUpscaler = secondaryRaw === "" ? null : secondaryRaw;
  const secondaryRate = Number(upscaleEls.secondaryRate.value);

  const request = {
    source: src.source,
    output_folder: outputFolder,
    mode: buildUpscaleMode(),
    main_upscaler: mainUpscaler,
    secondary_upscaler: secondaryUpscaler,
    secondary_rate: secondaryRate,
  };
  return { request };
}

// ---- 実行状態の遷移（要件 11.8, 11.9） ----

/** Running へ: 実行ボタンを無効化しキャンセルを有効化する（要件 11.8）。 */
function upscaleEnterRunning() {
  upscaleEls.run.disabled = true;
  upscaleEls.cancel.disabled = false;
}

/** Idle へ: 実行ボタンを有効化しキャンセルを無効化し購読を閉じる（要件 11.9）。 */
function upscaleFinish() {
  upscaleEls.run.disabled = false;
  upscaleEls.cancel.disabled = true;
  upscaleState.operationId = null;
  stopUpscaleCompleteSubscription();
  stopUpscaleProgressSubscription();
  stopUpscaleDownloadSubscription();
}

/**
 * 自 operation_id の upscaler://download-progress を購読し、遅延ダウンロードの
 * 進捗を「モデル取得中: 名前 N% (i/n)」として表示する（要件 4.1）。
 * 最初の upscale://progress を受けた後（convertStarted）は表示を更新しない。
 */
async function startUpscaleDownloadSubscription() {
  await stopUpscaleDownloadSubscription();
  try {
    upscaleState.downloadUnlisten = await tauriEvent.listen(
      "upscaler://download-progress",
      (evt) => {
        const p = evt.payload || {};
        if (!p || p.operation_id !== upscaleState.operationId) return;
        if (upscaleState.convertStarted) return;
        const hasPercent = p.percent !== null && p.percent !== undefined;
        const pct = hasPercent ? ` ${Number(p.percent)}%` : "";
        upscaleEls.progressText.textContent =
          `モデル取得中: ${p.upscaler_name || p.upscaler_id || ""}${pct} (${p.index}/${p.count})`;
        if (hasPercent) upscaleEls.progress.value = Number(p.percent);
      }
    );
  } catch (err) {
    renderError(upscaleEls.result, err);
  }
}

/** モデル取得進捗の購読を解除する。 */
async function stopUpscaleDownloadSubscription() {
  if (upscaleState.downloadUnlisten) {
    try {
      upscaleState.downloadUnlisten();
    } catch {
      /* 解除失敗は無視 */
    }
    upscaleState.downloadUnlisten = null;
  }
}

// ---- 進捗表示（upscale://progress の購読、要件 11.7, 11.10） ----
//
// UpscaleProgress = { operation_id, done, total, current }。
// current は入力パス（文字列）または null（初期イベント）。
// 進捗率は done/total（total=0 は 0%）。表示は実行中の operation_id に
// 一致するイベントだけを採用する（要件 11.7）。

/** 入力パス（絶対パス）からファイル名部分だけを取り出す。 */
function upscaleBaseName(path) {
  if (!path) return "";
  // Windows / POSIX 双方の区切りに対応する。
  const parts = String(path).split(/[\\/]/);
  return parts[parts.length - 1] || String(path);
}

/**
 * 進捗イベント（upscale://progress）の購読を開始する。
 * 既存の completeUnlisten と同様に管理し、二重購読を防ぐため先に解除する。
 * 進捗率と現在ファイルを upscale-progress / upscale-progress-text へ反映する。
 */
async function startUpscaleProgressSubscription() {
  await stopUpscaleProgressSubscription();
  try {
    upscaleState.progressUnlisten = await tauriEvent.listen(
      "upscale://progress",
      (evt) => {
        const p = evt.payload || {};
        // 実行中の operation_id に一致するイベントだけを表示する（要件 11.7）。
        if (!p || p.operation_id !== upscaleState.operationId) return;

        // 最初の変換進捗でモデル取得表示から変換進捗表示へ切り替える。
        upscaleState.convertStarted = true;
        const total = Number(p.total) || 0;
        const done = Number(p.done) || 0;
        // 対象総数が 0 件の場合は進捗率を 0% とする（要件 11.7）。
        const percent = total > 0 ? Math.round((done / total) * 100) : 0;
        upscaleEls.progress.value = percent;

        if (p.current) {
          // 「処理済み / 総数 - 現在ファイル名」の形式で表示する。
          upscaleEls.progressText.textContent =
            `${done} / ${total} - ${upscaleBaseName(p.current)}`;
        } else {
          // 現在ファイルが無い初期イベントは開始準備中として表示する。
          upscaleEls.progressText.textContent = `開始準備中…（0 / ${total}）`;
        }
      }
    );
  } catch (err) {
    renderError(upscaleEls.result, err);
  }
}

/** 進捗イベント購読を解除する。 */
async function stopUpscaleProgressSubscription() {
  if (upscaleState.progressUnlisten) {
    try {
      upscaleState.progressUnlisten();
    } catch {
      /* 解除失敗は無視 */
    }
    upscaleState.progressUnlisten = null;
  }
}

/**
 * 完了イベント（upscale://complete）の購読を開始する。
 * 実行/キャンセルの状態遷移（要件 11.9）を確実にしつつ、完了時は Operation_Report
 * を件数内訳付きで描画する（タスク 13.4、要件 14.5〜14.7, 15.1, 15.7）。
 *
 * payload は成功時 UpscaleReport（{ total, excluded, succeeded, conflicted,
 * failed, cancelled, messages }）、Preflight 拒否時は AppError 形状
 *（{ kind, message, path? }）。kind を持てばエラーとみなす。
 */
async function startUpscaleCompleteSubscription() {
  await stopUpscaleCompleteSubscription();
  try {
    upscaleState.completeUnlisten = await tauriEvent.listen(
      "upscale://complete",
      (evt) => {
        const payload = evt.payload || {};
        // 描画に使う operation_id は upscaleFinish() が null 化する前に控える。
        const opId = upscaleState.operationId;
        if (payload && payload.kind) {
          // Preflight 拒否などの全体エラー。レポート枠にもエラーを明示する。
          renderError(upscaleEls.result, payload);
          renderUpscaleReportError(payload, opId);
        } else {
          renderText(upscaleEls.result, "完了しました", true);
          renderUpscaleReport(payload, opId);
        }
        upscaleFinish();
        // 取得状態が変わっている可能性があるため一覧を再取得する（結果欄は維持）。
        refreshUpscalers(true);
      }
    );
  } catch (err) {
    renderError(upscaleEls.result, err);
  }
}

/** 完了イベント購読を解除する。 */
async function stopUpscaleCompleteSubscription() {
  if (upscaleState.completeUnlisten) {
    try {
      upscaleState.completeUnlisten();
    } catch {
      /* 解除失敗は無視 */
    }
    upscaleState.completeUnlisten = null;
  }
}

// ===========================================================================
// タスク 13.4: Operation_Report 表示と再実行状態の保持
//
// upscale://complete で届く UpscaleReport を、対象/除外/成功/衝突/失敗/キャンセル
// の 6 件数へ分けて表示し（要件 14.5）、messages 各件を入力パス→出力パス・理由と
// して関連付けて表示する（要件 14.6）。対象総数 0 件（選択0/空フォルダ/全除外）は
// 「対象なし」として成功（succeeded>0）と視覚的に区別する（要件 14.7）。再実行
// レポートは operation_id とタイムスタンプを併記して前回分と区別する（要件 15.1
// の UI 側、要件 15.7）。さらに最後に使った入力元・出力先・全設定・Upscaler・
// Secondary_Rate を localStorage へ保持し、再度開いた/実行した際に復元する
//（要件 15.7）。
// ===========================================================================

// 保持キー（localStorage）。他機能と衝突しない固有名にする。
const UPSCALE_SETTINGS_KEY = "tageditor.upscale.lastSettings";

/** operation_id を人が区別しやすい短い見出しへ整形する（タイムスタンプ併記）。 */
function upscaleReportHeading(opId) {
  const stamp = new Date().toLocaleString();
  const id = opId ? String(opId) : "(不明)";
  return `operation_id: ${id} / ${stamp}`;
}

/** 1 件のカウントを「ラベル: 件数」のチップとして作る。 */
function buildCountChip(label, value, extraClass) {
  const chip = document.createElement("span");
  chip.className = "report-count" + (extraClass ? " " + extraClass : "");
  const name = document.createElement("span");
  name.className = "report-count-label";
  name.textContent = label;
  const num = document.createElement("span");
  num.className = "report-count-value";
  num.textContent = String(Number(value) || 0);
  chip.appendChild(name);
  chip.appendChild(num);
  return chip;
}

/** device（{ label, fallback_reasons }）から表示文字列を作る。label が無ければ null。 */
function deviceLabelText(device) {
  if (!device || typeof device.label !== "string" || device.label === "") return null;
  return device.label;
}

/** device.fallback_reasons を改行区切りの title 文字列にする。空なら null。 */
function deviceReasonsTitle(device) {
  const reasons = device && Array.isArray(device.fallback_reasons) ? device.fallback_reasons : [];
  return reasons.length > 0 ? reasons.join("\n") : null;
}

/**
 * report.devices（[{ upscaler, device }]）を 1 行ずつ「<表示名>: <label>」で並べた
 * 要素を返す（要件 3.5）。表示名は取得済み entries から引き、無ければ id を使う。
 * devices が無い/空なら null（何も表示しない）。
 */
function buildUpscaleDevices(devices) {
  if (!Array.isArray(devices) || devices.length === 0) return null;
  const names = new Map(
    (upscaleState.entries || []).map((e) => [e.id, e.display_name || e.id])
  );
  const wrap = document.createElement("div");
  wrap.className = "report-devices";
  for (const d of devices) {
    const label = deviceLabelText(d && d.device);
    if (!label) continue;
    const row = document.createElement("div");
    row.className = "report-device";
    row.textContent = `${names.get(d.upscaler) || d.upscaler}: ${label}`;
    const title = deviceReasonsTitle(d.device);
    if (title) row.title = title;
    wrap.appendChild(row);
  }
  return wrap.children.length > 0 ? wrap : null;
}

/**
 * UpscaleReport を描画する（要件 14.5, 14.6, 14.7, 15.7）。
 * - 対象/除外/成功/衝突/失敗/キャンセルを別々の件数チップで表示する。
 * - 対象総数 0 件のときは「対象なし」を明示し、成功処理と区別する（要件 14.7）。
 * - messages 各件を入力パス→出力パス・理由として関連付けて表示する（要件 14.6）。
 * - operation_id とタイムスタンプを見出しに併記し、再実行分を前回と区別する
 *   （要件 15.7）。
 */
function renderUpscaleReport(report, opId) {
  const el = upscaleEls.report;
  if (!el) return;
  el.classList.remove("err");
  el.innerHTML = "";

  const rep = report || {};
  const total = Number(rep.total) || 0;
  const excluded = Number(rep.excluded) || 0;
  const succeeded = Number(rep.succeeded) || 0;
  const conflicted = Number(rep.conflicted) || 0;
  const failed = Number(rep.failed) || 0;
  const cancelled = Number(rep.cancelled) || 0;

  // 見出し（operation_id + タイムスタンプ）で再実行分を前回と区別する（要件 15.7）。
  const heading = document.createElement("div");
  heading.className = "report-heading";
  heading.textContent = upscaleReportHeading(opId);
  el.appendChild(heading);

  // 対象 0 件は成功処理と視覚的に区別する（要件 14.7）。
  if (total === 0) {
    el.classList.add("report-empty");
    const note = document.createElement("div");
    note.className = "report-empty-note";
    // 除外のみで 0 件になった場合は理由を補足する（選択0/空/全除外の区別）。
    note.textContent =
      excluded > 0
        ? `対象なし（対応画像がすべて除外されました: 除外 ${excluded} 件）`
        : "対象なし（選択0件、または空フォルダ）";
    el.appendChild(note);
  } else {
    el.classList.remove("report-empty");
  }

  // 件数内訳（対象/除外/成功/衝突/失敗/キャンセルを別々に、要件 14.5）。
  const counts = document.createElement("div");
  counts.className = "report-counts";
  counts.appendChild(buildCountChip("対象", total, "c-total"));
  counts.appendChild(buildCountChip("除外", excluded, "c-excluded"));
  counts.appendChild(buildCountChip("成功", succeeded, "c-succeeded"));
  counts.appendChild(buildCountChip("衝突", conflicted, "c-conflicted"));
  counts.appendChild(buildCountChip("失敗", failed, "c-failed"));
  // 変換未対応は失敗の内数。0 件のときは表示しない（要件 7.4）。
  const unsupported = Number(rep.unsupported) || 0;
  if (unsupported > 0) {
    counts.appendChild(buildCountChip("変換未対応", unsupported, "c-unsupported"));
  }
  counts.appendChild(buildCountChip("キャンセル", cancelled, "c-cancelled"));
  el.appendChild(counts);

  // 使用デバイス（report.devices がある場合のみ、要件 3.5）。
  const devicesEl = buildUpscaleDevices(rep.devices);
  if (devicesEl) el.appendChild(devicesEl);

  // メッセージ（入力パス→出力パス・理由、要件 14.6）。
  const messages = Array.isArray(rep.messages) ? rep.messages : [];
  if (messages.length > 0) {
    const ul = document.createElement("ul");
    ul.className = "report-messages";
    for (const m of messages) {
      ul.appendChild(buildReportMessage(m));
    }
    el.appendChild(ul);
  }
}

/**
 * ItemMessage = { input_path, output_path(nullable), reason } を 1 行へ描画する。
 * 入力パス→出力パスの対応と理由を関連付けて見せる（要件 14.6）。output_path が
 * null（除外・入力段階の失敗など）の場合は入力パスと理由のみを表示する。
 */
function buildReportMessage(m) {
  const li = document.createElement("li");
  li.className = "report-message";
  const msg = m || {};

  const paths = document.createElement("div");
  paths.className = "report-message-paths";
  const input = document.createElement("span");
  input.className = "report-input-path";
  input.textContent = msg.input_path || "(入力パス不明)";
  input.title = msg.input_path || "";
  paths.appendChild(input);

  if (msg.output_path) {
    const arrow = document.createElement("span");
    arrow.className = "report-path-arrow";
    arrow.textContent = " → ";
    paths.appendChild(arrow);
    const output = document.createElement("span");
    output.className = "report-output-path";
    output.textContent = msg.output_path;
    output.title = msg.output_path;
    paths.appendChild(output);
  }
  li.appendChild(paths);

  if (msg.reason) {
    const reason = document.createElement("div");
    reason.className = "report-message-reason";
    reason.textContent = msg.reason;
    li.appendChild(reason);
  }
  return li;
}

/**
 * 全体エラー（Preflight 拒否など）をレポート枠へ描画する。件数内訳は作れないため、
 * operation_id 見出しとエラーメッセージを示す（要件 14.7 の「成功処理として
 * 表示しない」に沿い、成功 0 の失敗として扱う）。
 */
function renderUpscaleReportError(err, opId) {
  const el = upscaleEls.report;
  if (!el) return;
  el.classList.add("err");
  el.classList.remove("report-empty");
  el.innerHTML = "";
  const heading = document.createElement("div");
  heading.className = "report-heading";
  heading.textContent = upscaleReportHeading(opId);
  el.appendChild(heading);
  const body = document.createElement("div");
  body.className = "report-error";
  body.textContent = "処理を開始できませんでした: " + formatError(err);
  el.appendChild(body);
}

// ---- 再実行状態の保持（localStorage、要件 15.7） ----

/**
 * 現在のパネル入力一式を localStorage へ保存する。入力元・出力先・方式/倍率/
 * 寸法/Crop・Main/Secondary・Secondary_Rate を保持する（要件 15.7）。
 * Current_Folder の具体的な画像集合は再実行時に再列挙する方針（要件 15.2）の
 * ため保持しない。入力元の種別（current / input）と Input_Folder パスのみ保持。
 */
function persistUpscaleSettings() {
  try {
    const settings = {
      sourceKind: upscaleEls.sourceInput.checked ? "input" : "current",
      inputFolder: upscaleEls.inputFolder.value,
      outputFolder: upscaleEls.outputFolder.value,
      mode: upscaleEls.modeTo.checked ? "scale_to" : "scale_by",
      scale: upscaleEls.scale.value,
      maxSide: upscaleEls.maxSide.value,
      targetW: upscaleEls.targetW.value,
      targetH: upscaleEls.targetH.value,
      crop: upscaleEls.crop.checked,
      mainUpscaler: upscaleEls.mainSelect.value,
      secondaryUpscaler: upscaleEls.secondarySelect.value,
      secondaryRate: upscaleEls.secondaryRate.value,
    };
    localStorage.setItem(UPSCALE_SETTINGS_KEY, JSON.stringify(settings));
  } catch {
    /* localStorage 不可環境では保持しない（機能継続を優先） */
  }
}

/**
 * 保存済みのパネル入力一式を localStorage から復元する（要件 15.7）。
 * Main/Secondary の select は list_upscalers 取得後に候補が埋まるため、ここで
 * 値を設定しても候補に無ければ無視される。候補確定後に再適用できるよう、復元した
 * 値は upscaleState.pendingUpscaler へ控える。
 */
function restoreUpscaleSettings() {
  let settings = null;
  try {
    const raw = localStorage.getItem(UPSCALE_SETTINGS_KEY);
    if (!raw) return;
    settings = JSON.parse(raw);
  } catch {
    return; // 壊れた保存値は無視する。
  }
  if (!settings || typeof settings !== "object") return;

  // 入力元の種別とフォルダ。
  if (settings.sourceKind === "input") {
    upscaleEls.sourceInput.checked = true;
  } else {
    upscaleEls.sourceCurrent.checked = true;
  }
  if (typeof settings.inputFolder === "string") {
    upscaleEls.inputFolder.value = settings.inputFolder;
  }
  if (typeof settings.outputFolder === "string") {
    upscaleEls.outputFolder.value = settings.outputFolder;
  }

  // 方式と各数値。
  if (settings.mode === "scale_to") {
    upscaleEls.modeTo.checked = true;
  } else {
    upscaleEls.modeBy.checked = true;
  }
  if (settings.scale != null) upscaleEls.scale.value = settings.scale;
  if (settings.maxSide != null) upscaleEls.maxSide.value = settings.maxSide;
  if (settings.targetW != null) upscaleEls.targetW.value = settings.targetW;
  if (settings.targetH != null) upscaleEls.targetH.value = settings.targetH;
  // 復元時は一旦活性化して退避値へ反映し、直後の updateUpscaleMode が 0 判定で再調整する。
  upscaleEls.crop.disabled = false;
  upscaleEls.crop.checked = !!settings.crop;

  // Secondary_Rate は range。値ラベルも同期する。
  if (settings.secondaryRate != null) {
    upscaleEls.secondaryRate.value = settings.secondaryRate;
  }

  // Main/Secondary は候補確定後に適用する（refreshUpscalers 後に反映）。
  upscaleState.pendingUpscaler = {
    main: settings.mainUpscaler || "",
    secondary: settings.secondaryUpscaler || "",
  };

  // 切替表示・ヒント・ラベルを復元値へ追従させる。
  updateUpscaleSource();
  updateUpscaleMode();
  upscaleEls.secondaryRateValue.textContent = Number(
    upscaleEls.secondaryRate.value
  ).toFixed(2);
}

/**
 * list_upscalers 取得後に、復元した Main/Secondary の選択を候補へ再適用する。
 * 候補に残っていれば選択を復元し、無ければ既定（populateUpscalerSelects の決定）
 * のままにする。
 */
function applyPendingUpscalerSelection() {
  const pending = upscaleState.pendingUpscaler;
  if (!pending) return;
  const mainHas = [...upscaleEls.mainSelect.options].some(
    (o) => o.value === pending.main && !o.disabled
  );
  if (pending.main && mainHas) {
    upscaleEls.mainSelect.value = pending.main;
  }
  const secHas = [...upscaleEls.secondarySelect.options].some(
    (o) => o.value === pending.secondary && !o.disabled
  );
  if (secHas) {
    upscaleEls.secondarySelect.value = pending.secondary;
  }
  // 一度適用したら消費する。
  upscaleState.pendingUpscaler = null;
}

// ---- 実行（start_upscale 呼び出し、要件 1.1, 11.1） ----

upscaleEls.run.addEventListener("click", async () => {
  const built = buildUpscaleRequest();
  if (built.error) {
    renderText(upscaleEls.result, built.error);
    return;
  }

  // 最後に使った入力元・出力先・全設定・Upscaler・Secondary_Rate を保持する
  //（要件 15.7）。再実行や再度パネルを開いた際に復元する。
  persistUpscaleSettings();

  // operation_id を払い出し、完了購読を張ってから別スレッド起動を要求する。
  // 再実行のたびに新しい operation_id を割り当て、前回 Report と区別する（要件 15.6, 15.7）。
  upscaleState.operationId = "upscale-" + Date.now();
  upscaleEnterRunning();
  upscaleEls.progress.value = 0;
  upscaleEls.progressText.textContent = "";
  if (upscaleEls.report) upscaleEls.report.textContent = "";
  upscaleState.convertStarted = false;
  await startUpscaleDownloadSubscription();
  await startUpscaleProgressSubscription();
  await startUpscaleCompleteSubscription();

  renderText(upscaleEls.result, "アップスケールを要求しました。処理中…");

  try {
    await invoke("start_upscale", {
      request: built.request,
      operationId: upscaleState.operationId,
    });
  } catch (err) {
    // 起動自体の失敗（引数不正など）。Preflight 由来の全体エラーは完了イベントで届く。
    renderError(upscaleEls.result, err);
    upscaleFinish();
  }
});

// ---- キャンセル（既存 cancel_operation を再利用、要件 12.1） ----

upscaleEls.cancel.addEventListener("click", async () => {
  if (!upscaleState.operationId) return;
  try {
    const requested = await invoke("cancel_operation", {
      operationId: upscaleState.operationId,
    });
    renderText(
      upscaleEls.result,
      requested
        ? "キャンセルを要求しました"
        : "対象の処理は登録されていません（既に完了/未開始）"
    );
  } catch (err) {
    renderError(upscaleEls.result, err);
  }
  // キャンセル要求後も完了/キャンセルは upscale://complete で届くため、ここでは
  // 状態遷移を待つ。完了イベントが来ない場合に備え、ボタンだけ戻しておく。
  upscaleEls.cancel.disabled = true;
});

// ---- Upscaler 一覧の表示（list_upscalers、要件 2.1〜2.5, 7.2） ----
//
// list_upscalers は UpscalerListing { entries, selection_order, model_dir_present }
// を返す。entries の各要素は { id, display_name, scale, downloadable, present,
// check_error, converter_available }。未取得でも選択可能なため option は disabled にしない。

/** entry から option のラベル文字列を作る（要件 2.2, 2.3, 7.2）。 */
function upscalerOptionLabel(entry) {
  let label = entry.display_name || entry.id;
  if (entry.downloadable) {
    label += entry.present ? "（取得済み）" : "（未取得）";
  }
  if (entry.converter_available === false) label += "・変換未対応";
  return label;
}

/** selection_order 順に並べた entries を返す（order に無い entry は末尾に定義順で付す）。 */
function orderedUpscalerEntries(listing) {
  const entries = Array.isArray(listing && listing.entries) ? listing.entries : [];
  const order = Array.isArray(listing && listing.selection_order)
    ? listing.selection_order
    : entries.map((e) => e.id);
  const byId = new Map(entries.map((e) => [e.id, e]));
  const seen = new Set();
  const result = [];
  for (const id of order) {
    if (byId.has(id) && !seen.has(id)) {
      seen.add(id);
      result.push(byId.get(id));
    }
  }
  for (const e of entries) if (!seen.has(e.id)) result.push(e);
  return result;
}

/**
 * Main / Secondary の select を UpscalerListing で埋める。
 * - 全 entries を selection_order 順に option 化する（disabled にしない）。
 * - Main 既定: 直前選択 → 復元値 → 最初の Present → 先頭。
 * - Secondary は先頭に「（なし）」を置き、直前選択が残っていれば維持する。
 */
function populateUpscalerSelects(listing) {
  const entries = orderedUpscalerEntries(listing);
  upscaleState.entries = entries;
  const prevMain = upscaleEls.mainSelect.value;
  const prevSecondary = upscaleEls.secondarySelect.value;
  const pending = upscaleState.pendingUpscaler;

  upscaleEls.mainSelect.innerHTML = "";
  upscaleEls.secondarySelect.innerHTML = "";
  const none = document.createElement("option");
  none.value = "";
  none.textContent = "（なし）";
  upscaleEls.secondarySelect.appendChild(none);

  if (entries.length === 0) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = "選択可能なアップスケーラーがありません";
    opt.disabled = true;
    opt.selected = true;
    upscaleEls.mainSelect.appendChild(opt);
    return;
  }

  for (const entry of entries) {
    const label = upscalerOptionLabel(entry);
    const m = document.createElement("option");
    m.value = entry.id;
    m.textContent = label;
    upscaleEls.mainSelect.appendChild(m);
    const s = document.createElement("option");
    s.value = entry.id;
    s.textContent = label;
    upscaleEls.secondarySelect.appendChild(s);
  }

  const ids = new Set(entries.map((e) => e.id));
  const firstPresent = entries.find((e) => e.present);
  let main = entries[0].id;
  if (prevMain && ids.has(prevMain)) main = prevMain;
  else if (pending && pending.main && ids.has(pending.main)) main = pending.main;
  else if (firstPresent) main = firstPresent.id;
  upscaleEls.mainSelect.value = main;

  upscaleEls.secondarySelect.value = ids.has(prevSecondary) ? prevSecondary : "";
}

/**
 * list_upscalers を呼んで Main/Secondary の select を更新する。
 * silent=true のときは結果欄を書き換えない（実行完了後の再取得用）。
 */
async function refreshUpscalers(silent) {
  const quiet = silent === true;
  if (!quiet) renderText(upscaleEls.result, "Upscaler 一覧を取得中…");
  try {
    const listing = (await invoke("list_upscalers")) || {};
    populateUpscalerSelects(listing);
    // 復元した Main/Secondary の選択を候補確定後に再適用する（要件 15.7）。
    applyPendingUpscalerSelection();
    if (quiet) return;
    const entries = orderedUpscalerEntries(listing);
    if (entries.length === 0) {
      renderText(upscaleEls.result, "選択可能なアップスケーラーがありません");
    } else {
      const presentCount = entries.filter((e) => e.present).length;
      renderText(
        upscaleEls.result,
        `アップスケーラー ${entries.length} 件（取得済み・組み込み ${presentCount} 件）`,
        true
      );
    }
  } catch (err) {
    if (!quiet) renderError(upscaleEls.result, err);
  }
}

upscaleEls.refresh.addEventListener("click", refreshUpscalers);

// パネル初回表示時にも一覧を取得する（タブクリックで data-panel="upscale" が
// 表示されたら 1 度だけ list_upscalers を呼ぶ）。
let upscalerListLoaded = false;
for (const tab of document.querySelectorAll('.ops-tab[data-tab="upscale"]')) {
  tab.addEventListener("click", () => {
    if (upscalerListLoaded) return;
    upscalerListLoaded = true;
    refreshUpscalers();
  });
}

// ---- アップスケールパネルの初期化 ----
// 最後に使った設定を復元する（要件 15.7）。復元内で updateUpscaleSource /
// updateUpscaleMode / Secondary_Rate ラベルも同期するため、復元後は既定の初期化を
// 重ねて呼ばない。保存値が無い（初回）場合は既定表示のまま初期化する。
restoreUpscaleSettings();
updateUpscaleSource();
updateUpscaleMode();
upscaleEls.secondaryRateValue.textContent = Number(
  upscaleEls.secondaryRate.value
).toFixed(2);

// ===========================================================================
// タスク 8.2: モデル管理タブ — サブタブ（Tagger / Upscaler）と Upscaler 一覧・DL
//
// Rust コマンド:
// - list_upscalers() → UpscalerListing { entries, selection_order, model_dir_present }
// - spawn_upscaler_download({ upscalerId, operationId })  別スレッド起動
// - cancel_operation({ operationId })
// イベント: upscaler://download-progress（UpscalerDownloadProgress）
// ===========================================================================

// ---- サブタブ（要件 6.4〜6.6） ----

const MODEL_SUBTABS = ["tagger", "upscaler"];
/** 選択中のサブタブ。常に MODEL_SUBTABS のいずれか 1 つ。 */
let modelSubTab = "tagger";

/** サブタブを選択する。aria-selected / tabindex / hidden / .active を一括更新する。 */
function selectModelSubTab(name) {
  if (!MODEL_SUBTABS.includes(name)) name = modelSubTab;
  modelSubTab = name;
  for (const n of MODEL_SUBTABS) {
    const tab = document.getElementById("model-subtab-" + n);
    const panel = document.getElementById("model-subpanel-" + n);
    const selected = n === name;
    if (tab) {
      tab.setAttribute("aria-selected", selected ? "true" : "false");
      tab.tabIndex = selected ? 0 : -1;
      tab.classList.toggle("active", selected);
    }
    // DOM は破棄せず hidden のみ切り替える（進行中 DL の表示を保つ）。
    if (panel) panel.hidden = !selected;
  }
}

for (const n of MODEL_SUBTABS) {
  const tab = document.getElementById("model-subtab-" + n);
  if (!tab) continue;
  tab.addEventListener("click", () => selectModelSubTab(n));
  tab.addEventListener("keydown", (e) => {
    const i = MODEL_SUBTABS.indexOf(n);
    let next = null;
    if (e.key === "ArrowRight") next = MODEL_SUBTABS[(i + 1) % MODEL_SUBTABS.length];
    else if (e.key === "ArrowLeft")
      next = MODEL_SUBTABS[(i - 1 + MODEL_SUBTABS.length) % MODEL_SUBTABS.length];
    if (next === null) return;
    e.preventDefault();
    selectModelSubTab(next);
    document.getElementById("model-subtab-" + next)?.focus();
  });
}
selectModelSubTab(modelSubTab);

// ---- Upscaler 一覧と DL ----

const upscalerCatalogEl = document.getElementById("upscaler-catalog");
const upscalerResultEl = document.getElementById("upscaler-result");

/**
 * 進行状態。upscalerDownloads[id] = {
 *   operationId, status("downloading"|"failed"|"cancelled"),
 *   percent(null=不明), bytesDone, bytesTotal, error, unlisten
 * }。一覧の再描画・サブタブ切替後も行へ復元する。完了時は削除する。
 */
const upscalerDownloads = {};

/** バイト数を人間可読にする。 */
function formatBytes(n) {
  if (!Number.isFinite(n) || n < 0) return "0 B";
  if (n < 1024) return n + " B";
  if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KiB";
  return (n / (1024 * 1024)).toFixed(1) + " MiB";
}

/** 1 エントリ分の行を構築する（進捗状態は applyUpscalerDownloadState で復元）。 */
function buildUpscalerRow(entry) {
  const row = document.createElement("div");
  row.className = "model-row";
  row.dataset.upscalerId = entry.id;

  const info = document.createElement("div");
  info.className = "model-info";
  const name = document.createElement("span");
  name.className = "model-name";
  name.textContent = entry.display_name;
  name.title = entry.id;
  const scale = document.createElement("span");
  scale.className = "model-family";
  scale.textContent = entry.scale + "x";
  info.appendChild(name);
  info.appendChild(scale);
  row.appendChild(info);

  const badge = document.createElement("span");
  if (!entry.downloadable) {
    badge.className = "model-badge present";
    badge.textContent = "組み込み（取得不要）";
  } else {
    badge.className = "model-badge " + (entry.present ? "present" : "not-present");
    badge.textContent = entry.present ? "取得済み" : "未取得";
  }
  row.appendChild(badge);

  if (entry.check_error) {
    const warn = document.createElement("span");
    warn.className = "inline-note";
    warn.textContent = "判定不能: " + entry.check_error;
    row.appendChild(warn);
  }

  if (entry.downloadable) {
    const actions = document.createElement("div");
    actions.className = "model-actions";
    const dlBtn = document.createElement("button");
    dlBtn.type = "button";
    dlBtn.className = "model-download-btn";
    dlBtn.textContent = entry.present ? "再ダウンロード" : "ダウンロード";
    dlBtn.addEventListener("click", () => startUpscalerDownload(entry.id));
    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "model-cancel-btn danger";
    cancelBtn.textContent = "キャンセル";
    cancelBtn.disabled = true;
    cancelBtn.addEventListener("click", () => cancelUpscalerDownload(entry.id));
    actions.appendChild(dlBtn);
    actions.appendChild(cancelBtn);
    row.appendChild(actions);

    const progWrap = document.createElement("div");
    progWrap.className = "model-progress-wrap";
    const prog = document.createElement("progress");
    prog.className = "model-progress";
    prog.max = 100;
    prog.value = 0;
    prog.hidden = true;
    const progText = document.createElement("span");
    progText.className = "model-progress-text inline-note";
    progWrap.appendChild(prog);
    progWrap.appendChild(progText);
    row.appendChild(progWrap);

    applyUpscalerDownloadState(row, entry.id);
  }
  return row;
}

/** upscalerDownloads[id] の状態を行の DL 要素へ反映する。 */
function applyUpscalerDownloadState(row, id) {
  const dlBtn = row.querySelector(".model-download-btn");
  const cancelBtn = row.querySelector(".model-cancel-btn");
  const prog = row.querySelector(".model-progress");
  const progText = row.querySelector(".model-progress-text");
  if (!dlBtn || !cancelBtn || !prog || !progText) return;
  const st = upscalerDownloads[id];
  const active = !!st && st.status === "downloading";
  dlBtn.disabled = active;
  cancelBtn.disabled = !active;
  if (!st) {
    prog.hidden = true;
    progText.textContent = "";
    return;
  }
  if (st.status === "downloading") {
    prog.hidden = false;
    if (st.percent == null) {
      // 総量不明: 不確定表示（value 属性を外す）+ 取得バイト数。
      prog.removeAttribute("value");
      progText.textContent = formatBytes(st.bytesDone) + " 取得済み";
    } else {
      prog.value = st.percent;
      progText.textContent = st.percent + "%";
    }
  } else {
    prog.hidden = true;
    progText.textContent =
      st.status === "cancelled"
        ? "キャンセルしました"
        : "失敗: " + formatError(st.error);
  }
}

function updateUpscalerRowById(id) {
  for (const row of upscalerCatalogEl.querySelectorAll(".model-row")) {
    if (row.dataset.upscalerId === id) applyUpscalerDownloadState(row, id);
  }
}

function releaseUpscalerListener(st) {
  if (st && st.unlisten) {
    try {
      st.unlisten();
    } catch {
      /* 解除失敗は無視 */
    }
    st.unlisten = null;
  }
}

/** upscaler://download-progress の 1 件を state へ反映する。 */
function handleUpscalerDownloadEvent(id, p) {
  const st = upscalerDownloads[id];
  if (!st || p.operation_id !== st.operationId) return;
  if (p.status === "completed") {
    releaseUpscalerListener(st);
    delete upscalerDownloads[id];
    refreshUpscalerCatalog();
    return;
  }
  if (p.status === "failed" || p.status === "cancelled") {
    releaseUpscalerListener(st);
    st.status = p.status;
    st.error = p.error || null;
    updateUpscalerRowById(id);
    return;
  }
  st.status = "downloading";
  st.percent = p.percent == null ? null : p.percent;
  st.bytesDone = p.bytes_done || 0;
  st.bytesTotal = p.bytes_total == null ? null : p.bytes_total;
  updateUpscalerRowById(id);
}

async function startUpscalerDownload(id) {
  const cur = upscalerDownloads[id];
  if (cur && cur.status === "downloading") return;
  releaseUpscalerListener(cur);
  const operationId = "upscaler-download-" + id + "-" + Date.now();
  const st = {
    operationId,
    status: "downloading",
    percent: 0,
    bytesDone: 0,
    bytesTotal: null,
    error: null,
    unlisten: null,
  };
  try {
    st.unlisten = await tauriEvent.listen("upscaler://download-progress", (evt) =>
      handleUpscalerDownloadEvent(id, evt.payload || {})
    );
  } catch (err) {
    renderError(upscalerResultEl, err);
    return;
  }
  upscalerDownloads[id] = st;
  updateUpscalerRowById(id);
  try {
    // 別スレッドで spawn し即戻る。以降は進捗イベントで状態を更新する。
    await invoke("spawn_upscaler_download", { upscalerId: id, operationId });
  } catch (err) {
    releaseUpscalerListener(st);
    st.status = "failed";
    st.error = err;
    updateUpscalerRowById(id);
    renderError(upscalerResultEl, err);
  }
}

async function cancelUpscalerDownload(id) {
  const st = upscalerDownloads[id];
  if (!st || st.status !== "downloading") return;
  try {
    await invoke("cancel_operation", { operationId: st.operationId });
    renderText(upscalerResultEl, "キャンセルを要求しました");
  } catch (err) {
    renderError(upscalerResultEl, err);
  }
  // 状態の確定は cancelled イベントで行う。
}

/** list_upscalers を取得して一覧を定義順に描画する。 */
async function refreshUpscalerCatalog() {
  try {
    const listing = (await invoke("list_upscalers")) || {};
    const entries = Array.isArray(listing.entries) ? listing.entries : [];
    upscalerCatalogEl.innerHTML = "";
    if (entries.length === 0) {
      const empty = document.createElement("p");
      empty.className = "inline-note";
      empty.textContent = "利用可能なアップスケーラーがありません";
      upscalerCatalogEl.appendChild(empty);
      renderText(upscalerResultEl, "");
      return;
    }
    for (const e of entries) upscalerCatalogEl.appendChild(buildUpscalerRow(e));
    const presentCount = entries.filter((e) => e.present).length;
    renderText(
      upscalerResultEl,
      `アップスケーラー ${entries.length} 件（取得済み・組み込み ${presentCount} 件）`,
      true
    );
  } catch (err) {
    renderError(upscalerResultEl, err);
  }
}

document
  .getElementById("upscaler-refresh")
  ?.addEventListener("click", refreshUpscalerCatalog);

// モデル管理タブの初回表示時に 1 度だけ読み込む。
let upscalerCatalogLoaded = false;
for (const tab of document.querySelectorAll('.ops-tab[data-tab="model"]')) {
  tab.addEventListener("click", () => {
    if (upscalerCatalogLoaded) return;
    upscalerCatalogLoaded = true;
    refreshUpscalerCatalog();
  });
}
