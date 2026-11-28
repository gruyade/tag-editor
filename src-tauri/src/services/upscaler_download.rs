//! アップスケーラー重みのダウンロード基盤（トランスポート抽象・排他・テスト用モック）。
//!
//! - [`WeightFetcher`]: 任意 URL をストリーム取得するトランスポート抽象。
//! - [`ActiveDownloads`] / [`DownloadGuard`]: id 単位の二重ダウンロード防止。
//! - `test_support::MockWeightFetcher`: テスト用モック。外部統合テスト
//!   （`tests/`）からも使えるよう `#[cfg(test)]` にせず公開する。
//!
//! `ModelDownloader` / `download_variant` には依存しない。

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{AppError, AppResult};
use crate::models::{UpscalerKind, UpscalerVariant};
use crate::services::upscaler_catalog::upscaler_weight_path;

/// 1 ファイルあたりの最大試行回数（`model_service::MAX_DOWNLOAD_ATTEMPTS` と同値）。
const MAX_DOWNLOAD_ATTEMPTS: usize = 3;
/// 読み取り無通信タイムアウト。
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// 進捗通知の最小間隔。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// 一時ファイルの接尾辞。
const TMP_SUFFIX: &str = ".download.tmp";

/// トランスポート層のエラー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// 読み取り無通信タイムアウト。
    Timeout,
    /// キャンセル（再試行しない）。
    Cancelled,
    /// その他の失敗（接続不可・HTTP 異常・読み取りエラー等）。
    Other(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Timeout => write!(f, "timeout"),
            FetchError::Cancelled => write!(f, "cancelled"),
            FetchError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for FetchError {}

/// 任意の HTTPS URL をストリームで取得するトランスポート抽象。
pub trait WeightFetcher: Send + Sync {
    /// `url` の本文を `out` へ書き出す。チャンクごとに `cancel` を確認し、
    /// `on_progress(bytes_done, bytes_total)` を通知する。戻り値は書き込んだ総バイト数。
    fn fetch(
        &self,
        url: &str,
        timeout: Duration,
        out: &mut dyn Write,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<u64, FetchError>;
}

/// ダウンロード進捗の統計値。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadStats {
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

/// id 単位の排他。取得開始時に [`try_acquire`](Self::try_acquire) し、Guard の Drop で解放する。
#[derive(Debug, Default)]
pub struct ActiveDownloads {
    active: Mutex<HashSet<String>>,
}

impl ActiveDownloads {
    pub fn new() -> Self {
        Self::default()
    }

    /// `id` が未取得中なら取得権を得る。取得中なら `None`。
    pub fn try_acquire(&self, id: &str) -> Option<DownloadGuard<'_>> {
        let mut set = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if set.insert(id.to_string()) {
            Some(DownloadGuard {
                owner: self,
                id: id.to_string(),
            })
        } else {
            None
        }
    }

    /// `id` が取得中か。
    pub fn is_active(&self, id: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }
}

impl ActiveDownloads {
    /// [`try_acquire`](Self::try_acquire) の所有版。`Arc` を保持するため別スレッドへ
    /// move でき、取得権の確認（同期）と保持（スレッド内）を同一ガードで両立できる。
    pub fn try_acquire_owned(self: &Arc<Self>, id: &str) -> Option<OwnedDownloadGuard> {
        let mut set = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if set.insert(id.to_string()) {
            Some(OwnedDownloadGuard {
                owner: Arc::clone(self),
                id: id.to_string(),
            })
        } else {
            None
        }
    }
}

/// 所有版の取得権（`Send + 'static`）。Drop で解放する。
#[derive(Debug)]
pub struct OwnedDownloadGuard {
    owner: Arc<ActiveDownloads>,
    id: String,
}

impl Drop for OwnedDownloadGuard {
    fn drop(&mut self) {
        self.owner
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// 取得権。Drop で解放する。
#[derive(Debug)]
pub struct DownloadGuard<'a> {
    owner: &'a ActiveDownloads,
    id: String,
}

impl Drop for DownloadGuard<'_> {
    fn drop(&mut self) {
        self.owner
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// 1 アップスケーラーの重みを取得して `<Model_Dir>/upscaler/<id>/` へ原子的に配置する。
///
/// 一時ファイルへ書き切ってから `rename` で確定するため、既存の重みは確定直前まで
/// 変更されない。失敗・キャンセル時は一時ファイルと、この呼び出しで新規作成した
/// 空ディレクトリを削除する。
pub fn download_upscaler_weight(
    fetcher: &dyn WeightFetcher,
    variant: &UpscalerVariant,
    base_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(DownloadStats),
) -> AppResult<PathBuf> {
    let (url, expected_sha256) = match &variant.kind {
        UpscalerKind::Downloadable { source } => (source.url.as_str(), source.sha256.as_str()),
        UpscalerKind::Builtin => {
            return Err(AppError::invalid_input(format!(
                "取得対象ではないアップスケーラーです: {}",
                variant.id
            )))
        }
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(AppError::cancelled("ダウンロードがキャンセルされました"));
    }
    let dest = upscaler_weight_path(base_dir, variant).ok_or_else(|| {
        AppError::invalid_input(format!("保存先を決定できません: {}", variant.id))
    })?;
    let dir = dest
        .parent()
        .ok_or_else(|| AppError::invalid_input("保存先ディレクトリを決定できません"))?
        .to_path_buf();
    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!("{file_name}{TMP_SUFFIX}"));

    let created_dir = !dir.exists();
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::from(e).with_path(dir.to_string_lossy().into_owned()))?;

    // 取得 → SHA-256 検証 → rename の順。検証に失敗した取得物は確定しない。
    let result = fetch_to_tmp(fetcher, url, &tmp, cancel, on_progress)
        .and_then(|()| verify_sha256(&tmp, expected_sha256, url))
        .and_then(|()| {
            std::fs::rename(&tmp, &dest)
                .map_err(|e| AppError::from(e).with_path(dest.to_string_lossy().into_owned()))
        });

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        if created_dir {
            // 空のときだけ削除される（非空なら失敗するので無視）。
            let _ = std::fs::remove_dir(&dir);
        }
    }
    result.map(|()| dest)
}

/// ファイルの SHA-256 を計算し、小文字 16 進で返す（64 KiB チャンクのストリーム）。
pub fn sha256_hex(path: &Path) -> AppResult<String> {
    use sha2::{Digest, Sha256};

    let with_path =
        |e: std::io::Error| AppError::from(e).with_path(path.to_string_lossy().into_owned());
    let mut file = std::fs::File::open(path).map_err(with_path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; FETCH_CHUNK_SIZE];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(with_path(e)),
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

/// 計算値と期待値（小文字 16 進）が等しいか。純粋関数。
pub fn digest_matches(actual: &str, expected: &str) -> bool {
    actual == expected
}

/// 一時ファイルの SHA-256 を期待値と照合する。不一致は再試行しない `Download` エラー。
fn verify_sha256(tmp: &Path, expected: &str, url: &str) -> AppResult<()> {
    let actual = sha256_hex(tmp)?;
    if digest_matches(&actual, expected) {
        return Ok(());
    }
    // 先頭 12 桁だけを示す（全桁は冗長なため）。
    let head = |s: &str| s.chars().take(12).collect::<String>();
    Err(AppError::download(format!(
        "取得物の SHA-256 が一致しません（期待 {}… / 実際 {}…）: {url}",
        head(expected),
        head(&actual)
    )))
}

/// 一時ファイルへ最大 [`MAX_DOWNLOAD_ATTEMPTS`] 回まで取得する。成功時は `sync_all` 済み。
fn fetch_to_tmp(
    fetcher: &dyn WeightFetcher,
    url: &str,
    tmp: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(DownloadStats),
) -> AppResult<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(tmp)
        .map_err(|e| AppError::from(e).with_path(tmp.to_string_lossy().into_owned()))?;

    let mut last_err = AppError::download("取得が行われませんでした");
    for _ in 0..MAX_DOWNLOAD_ATTEMPTS {
        if cancel.load(Ordering::SeqCst) {
            return Err(AppError::cancelled("ダウンロードがキャンセルされました"));
        }
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;

        let mut latest: Option<DownloadStats> = None;
        let mut last_emit: Option<Instant> = None;
        let fetched = fetcher.fetch(
            url,
            DOWNLOAD_TIMEOUT,
            &mut file,
            cancel,
            &mut |done, total| {
                let stats = DownloadStats {
                    bytes_done: done,
                    bytes_total: total,
                };
                latest = Some(stats);
                if last_emit.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_emit = Some(Instant::now());
                    on_progress(stats);
                }
            },
        );

        match fetched {
            Ok(written) => {
                let total = latest.and_then(|s| s.bytes_total);
                if written == 0 {
                    last_err = AppError::download(format!("取得結果が空です: {url}"));
                    continue;
                }
                if let Some(t) = total {
                    if t != written {
                        last_err = AppError::download(format!(
                            "取得サイズが一致しません（期待 {t} / 実際 {written}）: {url}"
                        ));
                        continue;
                    }
                }
                file.sync_all()?;
                on_progress(DownloadStats {
                    bytes_done: written,
                    bytes_total: total,
                });
                return Ok(());
            }
            Err(FetchError::Cancelled) => {
                return Err(AppError::cancelled("ダウンロードがキャンセルされました"));
            }
            Err(e) => {
                last_err = AppError::download(format!("取得に失敗しました（{url}）: {e}"));
            }
        }
    }
    Err(last_err)
}

/// 読み取りチャンクサイズ（64 KiB）。
const FETCH_CHUNK_SIZE: usize = 64 * 1024;
/// 接続タイムアウト。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// リダイレクト追従の最大回数。
const MAX_REDIRECTS: u32 = 5;

/// 実トランスポート。ureq 2.x の同期 API でストリーム取得する。
#[derive(Debug, Default, Clone, Copy)]
pub struct UreqWeightFetcher {
    /// テスト専用: `true` のとき http:// も許可する。本番の生成経路では常に `false`。
    allow_http: bool,
}

impl UreqWeightFetcher {
    /// 生成する（https のみ許可）。
    pub fn new() -> Self {
        Self { allow_http: false }
    }

    /// テスト専用: ローカル HTTP サーバへ接続できるよう http:// を許可する。
    #[cfg(test)]
    pub(crate) fn allow_http_for_test() -> Self {
        Self { allow_http: true }
    }
}

impl WeightFetcher for UreqWeightFetcher {
    fn fetch(
        &self,
        url: &str,
        timeout: Duration,
        out: &mut dyn Write,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<u64, FetchError> {
        // 大小文字を区別せず https のみ許可する（http は平文のため拒否）。
        if !self.allow_http
            && !url
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        {
            return Err(FetchError::Other(
                "https 以外の URL は取得できない".to_string(),
            ));
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(FetchError::Cancelled);
        }

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(CONNECT_TIMEOUT)
            .timeout_read(timeout)
            .redirects(MAX_REDIRECTS)
            .build();
        let response = match agent.get(url).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => {
                return Err(FetchError::Other(format!("HTTP ステータス異常: {code}")));
            }
            Err(e) => return Err(FetchError::Other(e.to_string())),
        };

        let total = response
            .header("Content-Length")
            .and_then(|v| v.trim().parse::<u64>().ok());
        let mut reader = response.into_reader();
        let mut buf = vec![0u8; FETCH_CHUNK_SIZE];
        let mut done: u64 = 0;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(FetchError::Cancelled);
            }
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Err(FetchError::Timeout);
                }
                Err(e) => return Err(FetchError::Other(e.to_string())),
            };
            out.write_all(&buf[..n])
                .map_err(|e| FetchError::Other(e.to_string()))?;
            done += n as u64;
            on_progress(done, total);
        }
        Ok(done)
    }
}

/// テスト用の補助。外部統合テストからも使えるよう公開する（本番コードからは使わない）。
pub mod test_support {
    use super::{FetchError, WeightFetcher};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    /// バイト列の SHA-256（小文字 16 進）。テストで内容に一致するカタログ値を作るために使う。
    pub fn sha256_of_bytes(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// チャンクごとに失敗地点を指定するための種別。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum MockFailure {
        Other(String),
        Timeout,
    }

    /// テスト用 [`WeightFetcher`]。
    ///
    /// 動作: 呼び出しごとに `chunks` を先頭から順に処理する。チャンク `i`（0 始まり）の
    /// 処理前に、(1) `cancel` が立っていれば `Cancelled`、(2) `fail_at == Some((i, f))`
    /// なら失敗、(3) `cancel_at == Some(i)` なら `cancel` を立てて `Cancelled`、の順で判定する。
    /// 通過したチャンクは `out` へ書き込み、`on_progress` を通知する。
    /// 全チャンク通過で書き込んだ総バイト数を返す。
    /// `fail_at` / `cancel_at` の `i` が `chunks.len()` 以上なら（末尾チャンク処理後の判定は
    /// 行わないため）発動しない。
    #[derive(Debug, Default)]
    pub struct MockWeightFetcher {
        pub chunks: Vec<Vec<u8>>,
        /// 通知する総量。`None` で総量不明。
        pub total: Option<u64>,
        pub fail_at: Option<(usize, MockFailure)>,
        pub cancel_at: Option<usize>,
        calls: AtomicUsize,
        urls: Mutex<Vec<String>>,
    }

    impl MockWeightFetcher {
        /// チャンク列から生成する。総量は連結長（`Some`）。
        pub fn new(chunks: Vec<Vec<u8>>) -> Self {
            let total = chunks.iter().map(|c| c.len() as u64).sum();
            Self {
                chunks,
                total: Some(total),
                ..Self::default()
            }
        }

        pub fn with_total(mut self, total: Option<u64>) -> Self {
            self.total = total;
            self
        }

        pub fn with_failure_at(mut self, chunk: usize, failure: MockFailure) -> Self {
            self.fail_at = Some((chunk, failure));
            self
        }

        pub fn with_cancel_at(mut self, chunk: usize) -> Self {
            self.cancel_at = Some(chunk);
            self
        }

        /// `fetch` の呼び出し回数。
        pub fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        /// 呼び出された URL の記録。
        pub fn requested_urls(&self) -> Vec<String> {
            self.urls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    impl WeightFetcher for MockWeightFetcher {
        fn fetch(
            &self,
            url: &str,
            _timeout: Duration,
            out: &mut dyn Write,
            cancel: &AtomicBool,
            on_progress: &mut dyn FnMut(u64, Option<u64>),
        ) -> Result<u64, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.urls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(url.to_string());

            let mut done: u64 = 0;
            for (i, chunk) in self.chunks.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    return Err(FetchError::Cancelled);
                }
                if let Some((k, f)) = &self.fail_at {
                    if *k == i {
                        return Err(match f {
                            MockFailure::Other(m) => FetchError::Other(m.clone()),
                            MockFailure::Timeout => FetchError::Timeout,
                        });
                    }
                }
                if self.cancel_at == Some(i) {
                    cancel.store(true, Ordering::SeqCst);
                    return Err(FetchError::Cancelled);
                }
                out.write_all(chunk)
                    .map_err(|e| FetchError::Other(e.to_string()))?;
                done += chunk.len() as u64;
                on_progress(done, self.total);
            }
            Ok(done)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{MockFailure, MockWeightFetcher};
    use super::*;
    use std::sync::atomic::Ordering;

    const T: Duration = Duration::from_secs(1);

    /// `run` の結果（戻り値・書き込まれたバイト列・進捗通知列）。
    type RunResult = (Result<u64, FetchError>, Vec<u8>, Vec<(u64, Option<u64>)>);

    fn run(m: &MockWeightFetcher, cancel: &AtomicBool) -> RunResult {
        let mut out = Vec::new();
        let mut prog = Vec::new();
        let r = m.fetch("https://x/y", T, &mut out, cancel, &mut |d, t| {
            prog.push((d, t))
        });
        (r, out, prog)
    }

    #[test]
    fn active_downloads_exclusive_per_id() {
        let a = ActiveDownloads::new();
        let g = a.try_acquire("x").expect("first");
        assert!(a.try_acquire("x").is_none());
        assert!(a.try_acquire("y").is_some());
        assert!(a.is_active("x"));
        drop(g);
        assert!(!a.is_active("x"));
        assert!(a.try_acquire("x").is_some());
    }

    #[test]
    fn mock_success_writes_all_and_reports_progress() {
        let m = MockWeightFetcher::new(vec![vec![1, 2], vec![3]]);
        let (r, out, prog) = run(&m, &AtomicBool::new(false));
        assert_eq!(r, Ok(3));
        assert_eq!(out, vec![1, 2, 3]);
        assert_eq!(prog, vec![(2, Some(3)), (3, Some(3))]);
        assert_eq!(m.call_count(), 1);
        assert_eq!(m.requested_urls(), vec!["https://x/y".to_string()]);
    }

    #[test]
    fn mock_unknown_total() {
        let m = MockWeightFetcher::new(vec![vec![9]]).with_total(None);
        let (_, _, prog) = run(&m, &AtomicBool::new(false));
        assert_eq!(prog, vec![(1, None)]);
    }

    #[test]
    fn mock_fails_at_chunk() {
        let m = MockWeightFetcher::new(vec![vec![1], vec![2], vec![3]])
            .with_failure_at(1, MockFailure::Timeout);
        let (r, out, _) = run(&m, &AtomicBool::new(false));
        assert_eq!(r, Err(FetchError::Timeout));
        assert_eq!(out, vec![1]);
        let m = MockWeightFetcher::new(vec![vec![1]])
            .with_failure_at(0, MockFailure::Other("boom".into()));
        let (r, out, _) = run(&m, &AtomicBool::new(false));
        assert_eq!(r, Err(FetchError::Other("boom".into())));
        assert!(out.is_empty());
    }

    #[test]
    fn mock_cancel_at_sets_flag() {
        let m = MockWeightFetcher::new(vec![vec![1], vec![2]]).with_cancel_at(1);
        let cancel = AtomicBool::new(false);
        let (r, out, _) = run(&m, &cancel);
        assert_eq!(r, Err(FetchError::Cancelled));
        assert_eq!(out, vec![1]);
        assert!(cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn mock_precancelled_returns_cancelled_without_writing() {
        let m = MockWeightFetcher::new(vec![vec![1]]);
        let (r, out, _) = run(&m, &AtomicBool::new(true));
        assert_eq!(r, Err(FetchError::Cancelled));
        assert!(out.is_empty());
        assert_eq!(m.call_count(), 1);
    }

    // ---- download_upscaler_weight ----

    use crate::error::AppErrorKind;
    use crate::models::UpscalerSource;
    use tempfile::tempdir;

    /// 取得内容 `payload` に一致する SHA-256 を持つカタログ項目。
    fn variant_for(payload: &[u8]) -> UpscalerVariant {
        let mut v = variant();
        if let UpscalerKind::Downloadable { source } = &mut v.kind {
            source.sha256 = super::test_support::sha256_of_bytes(payload);
        }
        v
    }

    fn variant() -> UpscalerVariant {
        UpscalerVariant {
            id: "up-x".into(),
            display_name: "Up X".into(),
            scale: 4,
            kind: UpscalerKind::Downloadable {
                source: UpscalerSource {
                    url: "https://example.com/w.pth".into(),
                    file_name: "w.pth".into(),
                    sha256: "0".repeat(64),
                },
            },
        }
    }

    /// モックの全チャンクを連結した内容に一致する SHA-256 のカタログで取得する。
    fn dl(
        m: &MockWeightFetcher,
        base: &Path,
        cancel: &AtomicBool,
    ) -> (AppResult<PathBuf>, Vec<DownloadStats>) {
        let payload: Vec<u8> = m.chunks.concat();
        dl_with(m, &variant_for(&payload), base, cancel)
    }

    fn dl_with(
        m: &MockWeightFetcher,
        v: &UpscalerVariant,
        base: &Path,
        cancel: &AtomicBool,
    ) -> (AppResult<PathBuf>, Vec<DownloadStats>) {
        let mut stats = Vec::new();
        let r = download_upscaler_weight(m, v, base, cancel, &mut |s| stats.push(s));
        (r, stats)
    }

    #[test]
    fn digest_matches_is_exact_comparison() {
        assert!(digest_matches("abc", "abc"));
        assert!(!digest_matches("abc", "abd"));
        assert!(!digest_matches("abc", "ABC"));
    }

    #[test]
    fn sha256_hex_matches_known_vector_and_streams_large_input() {
        let d = tempdir().unwrap();
        let p = d.path().join("f.bin");
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_hex(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 64 KiB を超える入力（複数チャンク）でも一括計算と一致する。
        let big: Vec<u8> = (0..(FETCH_CHUNK_SIZE * 2 + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&p, &big).unwrap();
        assert_eq!(
            sha256_hex(&p).unwrap(),
            super::test_support::sha256_of_bytes(&big)
        );
    }

    #[test]
    fn download_sha256_mismatch_is_not_retried_and_cleans_up() {
        let d = tempdir().unwrap();
        let m = MockWeightFetcher::new(vec![vec![1, 2, 3]]);
        // variant() の期待値は "0" × 64 で内容と一致しない。
        let (r, _) = dl_with(&m, &variant(), d.path(), &AtomicBool::new(false));
        let e = r.unwrap_err();
        assert_eq!(e.kind, AppErrorKind::Download);
        assert!(e.message.contains(&"0".repeat(12)));
        assert!(e
            .message
            .contains(&super::test_support::sha256_of_bytes(&[1, 2, 3])[..12]));
        assert!(e.message.contains("https://example.com/w.pth"));
        assert_eq!(m.call_count(), 1);
        assert!(!tmp_of(d.path()).exists());
        assert!(!dest_of(d.path()).exists());
        assert!(!dest_of(d.path()).parent().unwrap().exists());
    }

    #[test]
    fn download_sha256_mismatch_keeps_existing_weight() {
        let d = tempdir().unwrap();
        let dest = dest_of(d.path());
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, b"old").unwrap();
        let m = MockWeightFetcher::new(vec![vec![9, 9]]);
        let (r, _) = dl_with(&m, &variant(), d.path(), &AtomicBool::new(false));
        assert_eq!(r.unwrap_err().kind, AppErrorKind::Download);
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert!(!tmp_of(d.path()).exists());
    }

    #[test]
    fn download_keeps_legacy_pth_in_directory() {
        // 既存の `.pth`（旧カタログの保存名）が残るディレクトリへ ONNX を取得しても消さない。
        let d = tempdir().unwrap();
        let mut v = variant_for(&[5, 6]);
        if let UpscalerKind::Downloadable { source } = &mut v.kind {
            source.url = "https://example.com/w.onnx".into();
            source.file_name = "w.onnx".into();
        }
        let onnx = upscaler_weight_path(d.path(), &v).unwrap();
        let pth = onnx.with_file_name("legacy.pth");
        std::fs::create_dir_all(onnx.parent().unwrap()).unwrap();
        std::fs::write(&pth, b"legacy").unwrap();
        let m = MockWeightFetcher::new(vec![vec![5, 6]]);
        let (r, _) = dl_with(&m, &v, d.path(), &AtomicBool::new(false));
        assert_eq!(r.unwrap(), onnx);
        assert_eq!(std::fs::read(&onnx).unwrap(), vec![5, 6]);
        assert_eq!(std::fs::read(&pth).unwrap(), b"legacy");
    }

    fn dest_of(base: &Path) -> PathBuf {
        upscaler_weight_path(base, &variant()).unwrap()
    }

    fn tmp_of(base: &Path) -> PathBuf {
        dest_of(base).with_file_name("w.pth.download.tmp")
    }

    #[test]
    fn download_success_new() {
        let d = tempdir().unwrap();
        let m = MockWeightFetcher::new(vec![vec![1, 2], vec![3]]);
        let (r, stats) = dl(&m, d.path(), &AtomicBool::new(false));
        let p = r.unwrap();
        assert_eq!(p, dest_of(d.path()));
        assert_eq!(std::fs::read(&p).unwrap(), vec![1, 2, 3]);
        assert!(!tmp_of(d.path()).exists());
        let last = stats.last().unwrap();
        assert_eq!((last.bytes_done, last.bytes_total), (3, Some(3)));
    }

    #[test]
    fn download_success_overwrites_existing() {
        let d = tempdir().unwrap();
        let dest = dest_of(d.path());
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, b"old").unwrap();
        let m = MockWeightFetcher::new(vec![vec![7, 8, 9, 10]]);
        let (r, _) = dl(&m, d.path(), &AtomicBool::new(false));
        assert!(r.is_ok());
        assert_eq!(std::fs::read(&dest).unwrap(), vec![7, 8, 9, 10]);
        assert!(!tmp_of(d.path()).exists());
    }

    #[test]
    fn download_failure_keeps_existing_and_retries_three_times() {
        let d = tempdir().unwrap();
        let dest = dest_of(d.path());
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, b"old").unwrap();
        let m =
            MockWeightFetcher::new(vec![vec![1], vec![2]]).with_failure_at(1, MockFailure::Timeout);
        let (r, _) = dl(&m, d.path(), &AtomicBool::new(false));
        assert_eq!(r.unwrap_err().kind, AppErrorKind::Download);
        assert_eq!(m.call_count(), MAX_DOWNLOAD_ATTEMPTS);
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert!(!tmp_of(d.path()).exists());
    }

    #[test]
    fn download_failure_removes_new_dir() {
        let d = tempdir().unwrap();
        let m = MockWeightFetcher::new(vec![vec![1]])
            .with_failure_at(0, MockFailure::Other("boom".into()));
        let (r, _) = dl(&m, d.path(), &AtomicBool::new(false));
        assert_eq!(r.unwrap_err().kind, AppErrorKind::Download);
        assert!(!dest_of(d.path()).parent().unwrap().exists());
    }

    #[test]
    fn download_precancelled_does_nothing() {
        let d = tempdir().unwrap();
        let m = MockWeightFetcher::new(vec![vec![1]]);
        let (r, _) = dl(&m, d.path(), &AtomicBool::new(true));
        assert_eq!(r.unwrap_err().kind, AppErrorKind::Cancelled);
        assert_eq!(m.call_count(), 0);
        assert!(!dest_of(d.path()).parent().unwrap().exists());
    }

    #[test]
    fn download_cancel_midway_not_retried_and_keeps_existing() {
        let d = tempdir().unwrap();
        let dest = dest_of(d.path());
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, b"old").unwrap();
        let m = MockWeightFetcher::new(vec![vec![1], vec![2]]).with_cancel_at(1);
        let (r, _) = dl(&m, d.path(), &AtomicBool::new(false));
        assert_eq!(r.unwrap_err().kind, AppErrorKind::Cancelled);
        assert_eq!(m.call_count(), 1);
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert!(!tmp_of(d.path()).exists());
    }

    #[test]
    fn download_size_mismatch_is_download_error() {
        let d = tempdir().unwrap();
        let m = MockWeightFetcher::new(vec![vec![1, 2, 3]]).with_total(Some(10));
        let (r, _) = dl(&m, d.path(), &AtomicBool::new(false));
        assert_eq!(r.unwrap_err().kind, AppErrorKind::Download);
        assert_eq!(m.call_count(), MAX_DOWNLOAD_ATTEMPTS);
        assert!(!dest_of(d.path()).exists());
    }

    #[test]
    fn download_zero_bytes_is_download_error() {
        let d = tempdir().unwrap();
        let m = MockWeightFetcher::new(vec![vec![]]);
        let (r, _) = dl(&m, d.path(), &AtomicBool::new(false));
        assert_eq!(r.unwrap_err().kind, AppErrorKind::Download);
        assert!(!dest_of(d.path()).exists());
    }

    #[test]
    fn download_builtin_is_invalid_input() {
        let d = tempdir().unwrap();
        let mut v = variant();
        v.kind = UpscalerKind::Builtin;
        let m = MockWeightFetcher::new(vec![vec![1]]);
        let r = download_upscaler_weight(&m, &v, d.path(), &AtomicBool::new(false), &mut |_| {});
        assert_eq!(r.unwrap_err().kind, AppErrorKind::InvalidInput);
    }

    #[test]
    fn mock_counts_calls() {
        let m = MockWeightFetcher::new(vec![vec![1]]);
        let c = AtomicBool::new(false);
        let _ = run(&m, &c);
        let _ = run(&m, &c);
        assert_eq!(m.call_count(), 2);
    }

    // ---- UreqWeightFetcher 統合（ローカル TcpListener の簡易 HTTP サーバ） ----

    /// 接続ごとにリクエストパスを読み、`route(path)` が返す生のレスポンスを書いて閉じる。
    /// `conns` 回受け付けたら終了する。戻り値は (ポート, スレッド)。
    fn spawn_http_server(
        conns: usize,
        route: impl Fn(&str, u16) -> Vec<u8> + Send + 'static,
    ) -> (u16, std::thread::JoinHandle<()>) {
        use std::io::BufRead;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for _ in 0..conns {
                let (mut s, _) = listener.accept().unwrap();
                let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                // ヘッダ終端まで読み捨てる。
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap() == 0 || h == "\r\n" {
                        break;
                    }
                }
                s.write_all(&route(&path, port)).unwrap();
                let _ = s.flush();
                // 送信側のみ閉じ、クライアントが読み切って閉じるまで待つ
                // （即 close による RST で末尾が欠落するのを防ぐ）。
                let _ = s.shutdown(std::net::Shutdown::Write);
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let mut sink = Vec::new();
                let _ = reader.read_to_end(&mut sink);
            }
        });
        (port, h)
    }

    fn ok_response(body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    #[test]
    fn ureq_fetches_full_body_with_content_length() {
        // 本文は小さめ（4 KiB）にする。この開発機ではループバック通信を検査する
        // セキュリティソフトの影響で、十数 KiB 以上の応答の末尾セグメントが欠落する
        // 現象を素の TcpStream クライアントでも確認したため（ureq 側の問題ではない）。
        let body: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let b = body.clone();
        let (port, h) = spawn_http_server(1, move |_, _| ok_response(&b));
        let f = UreqWeightFetcher::allow_http_for_test();
        let mut out = Vec::new();
        let mut last = None;
        let r = f.fetch(
            &format!("http://127.0.0.1:{port}/w.pth"),
            Duration::from_secs(5),
            &mut out,
            &AtomicBool::new(false),
            &mut |d, t| last = Some((d, t)),
        );
        h.join().unwrap();
        assert_eq!(r, Ok(body.len() as u64));
        assert_eq!(out, body);
        assert_eq!(last, Some((body.len() as u64, Some(body.len() as u64))));
    }

    #[test]
    fn ureq_follows_302_redirect() {
        let (port, h) = spawn_http_server(2, |path, port| {
            if path == "/start" {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes()
            } else {
                ok_response(b"redirected")
            }
        });
        let f = UreqWeightFetcher::allow_http_for_test();
        let mut out = Vec::new();
        let r = f.fetch(
            &format!("http://127.0.0.1:{port}/start"),
            Duration::from_secs(5),
            &mut out,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        h.join().unwrap();
        assert_eq!(r, Ok(10));
        assert_eq!(out, b"redirected");
    }

    #[test]
    fn ureq_rejects_http_url() {
        let f = UreqWeightFetcher::new();
        let mut out = Vec::new();
        let r = f.fetch(
            "http://example.com/a.pth",
            Duration::from_secs(1),
            &mut out,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        assert!(matches!(r, Err(FetchError::Other(_))));
        assert!(out.is_empty());
    }

    /// 実接続テスト（`#[ignore]`、CI では実行しない）。
    /// `UreqWeightFetcher::new()` で https://github.com へ接続し、TLS ハンドシェイクが
    /// 成立することを確認する。HTTP ステータス異常は TLS 成立後の結果なので成功扱い。
    /// TLS/証明書エラー（UnknownIssuer 等）やその他の接続失敗のみ失敗とする。
    /// 実行: `cargo test --lib -- --ignored ureq_real_tls_handshake_github`
    #[test]
    #[ignore = "実ネットワーク接続が必要"]
    fn ureq_real_tls_handshake_github() {
        let f = UreqWeightFetcher::new();
        let mut out = Vec::new();
        let r = f.fetch(
            "https://github.com",
            Duration::from_secs(15),
            &mut out,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        match r {
            Ok(_) => {}
            Err(FetchError::Other(msg)) if msg.starts_with("HTTP ステータス異常") => {}
            Err(e) => panic!("TLS ハンドシェイク失敗: {e:?}"),
        }
    }
}
