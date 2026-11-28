//! 進捗ブリッジ（要件 16.7, 17.6）。
//!
//! 長時間処理は 1 件処理するごとに [`Progress`] を通知する。Core の処理関数
//! （[`crate::services::inference_service::run_inference`] など）は Tauri に依存せず
//! `&mut dyn FnMut(Progress)` を受け取る設計であり、通知先を差し替え可能にする。
//!
//! 本モジュールは通知先を抽象する [`ProgressEmitter`] トレイトを定義する。
//!
//! - アプリ層（タスク 21 のバイナリ配線）では `tauri::AppHandle` を包む実装が
//!   [`ProgressEmitter::emit`] 内で `AppHandle::emit` を呼び、フロントエンドへ
//!   イベントを送出する。実 `emit` は実行中のアプリを要するため、この実装は
//!   アプリバイナリ側に置く。
//! - 単体テストでは通知を [`Vec`] に蓄積するモック実装（[`RecordingEmitter`]）を
//!   用い、実行中のアプリなしで進捗系列を検証できる。
//!
//! [`ProgressEmitter::as_callback`] は、`&mut dyn FnMut(Progress)` を要求する
//! Core 関数へエミッタを橋渡しするためのアダプタを返す。

#[cfg(test)]
use crate::models::UpscalerDownloadStatus;
use crate::models::{Progress, UpscaleProgress, UpscalerDownloadProgress};

/// 進捗通知先の抽象。
///
/// 実装は 1 件の [`Progress`] を受け取り、任意の手段（Tauri イベント送出・
/// ログ・テスト用の蓄積など）で通知する。`emit` は処理ループから高頻度に
/// 呼ばれ得るため、失敗しても処理自体は継続させる（戻り値を持たせず、実装側で
/// 送出失敗を握りつぶすか記録する）設計とする。
pub trait ProgressEmitter {
    /// 1 件分の進捗を通知する。
    fn emit(&mut self, progress: Progress);

    /// `&mut dyn FnMut(Progress)` を要求する Core 関数へ渡すためのクロージャを返す。
    ///
    /// 返り値は本エミッタを可変借用するクロージャで、`run_inference` などの
    /// `progress: &mut dyn FnMut(Progress)` 引数へそのまま渡せる。
    fn as_callback(&mut self) -> Box<dyn FnMut(Progress) + '_>
    where
        Self: Sized,
    {
        Box::new(move |p: Progress| self.emit(p))
    }
}

/// 任意の `FnMut(Progress)` を [`ProgressEmitter`] として扱うアダプタ。
///
/// 既存のクロージャ資産をエミッタ境界へ持ち込むために用いる。
pub struct FnEmitter<F: FnMut(Progress)>(pub F);

impl<F: FnMut(Progress)> ProgressEmitter for FnEmitter<F> {
    fn emit(&mut self, progress: Progress) {
        (self.0)(progress)
    }
}

/// 通知された進捗を順に蓄積するテスト用エミッタ。
///
/// 実行中のアプリなしで進捗系列（`done`/`total` の推移や `operation_id`）を
/// 検証するために用いる。
#[derive(Debug, Default)]
pub struct RecordingEmitter {
    /// 受け取った進捗を受信順に保持する。
    pub events: Vec<Progress>,
}

impl RecordingEmitter {
    /// 空のレコーダを生成する。
    pub fn new() -> Self {
        Self { events: Vec::new() }
    }
}

impl ProgressEmitter for RecordingEmitter {
    fn emit(&mut self, progress: Progress) {
        self.events.push(progress);
    }
}

/// Folder_Upscaling 専用の進捗通知先の抽象。
///
/// [`crate::services::upscale_service::run_upscale`] は現在ファイルパスを持つ
/// [`UpscaleProgress`] を `&mut dyn FnMut(UpscaleProgress)` で通知する。既存
/// [`ProgressEmitter`]（[`Progress`] 用）とは別 DTO のため、専用の通知先抽象を
/// 設ける（設計判断: 既存 `Progress`／推論イベントを不変に保つ）。
///
/// - アプリ層では `tauri::AppHandle` を包む実装が `emit` 内で `AppHandle::emit`
///   を呼び、`upscale://progress` イベントをフロントエンドへ送出する。
/// - 単体テストでは通知を [`Vec`] に蓄積する [`RecordingUpscaleEmitter`] を用いる。
pub trait UpscaleProgressEmitter {
    /// 1 件分のアップスケール進捗を通知する。
    fn emit(&mut self, progress: UpscaleProgress);

    /// `&mut dyn FnMut(UpscaleProgress)` を要求する Core 関数へ渡すクロージャを返す。
    fn as_callback(&mut self) -> Box<dyn FnMut(UpscaleProgress) + '_>
    where
        Self: Sized,
    {
        Box::new(move |p: UpscaleProgress| self.emit(p))
    }
}

/// 任意の `FnMut(UpscaleProgress)` を [`UpscaleProgressEmitter`] として扱うアダプタ。
pub struct FnUpscaleEmitter<F: FnMut(UpscaleProgress)>(pub F);

impl<F: FnMut(UpscaleProgress)> UpscaleProgressEmitter for FnUpscaleEmitter<F> {
    fn emit(&mut self, progress: UpscaleProgress) {
        (self.0)(progress)
    }
}

/// 通知された [`UpscaleProgress`] を順に蓄積するテスト用エミッタ。
///
/// 実行中のアプリなしで進捗系列（`done`/`total`/`current` の推移や
/// `operation_id`）を検証するために用いる。
#[derive(Debug, Default)]
pub struct RecordingUpscaleEmitter {
    /// 受け取った進捗を受信順に保持する。
    pub events: Vec<UpscaleProgress>,
}

impl RecordingUpscaleEmitter {
    /// 空のレコーダを生成する。
    pub fn new() -> Self {
        Self { events: Vec::new() }
    }
}

impl UpscaleProgressEmitter for RecordingUpscaleEmitter {
    fn emit(&mut self, progress: UpscaleProgress) {
        self.events.push(progress);
    }
}

/// アップスケーラー重み取得の進捗通知先の抽象（要件 4.1, 5.4）。
///
/// ペイロードは [`UpscalerDownloadProgress`]。`upscale://progress` の DTO
/// （[`UpscaleProgress`]）とは分離する。
///
/// 終端イベント（`Completed` / `Failed` / `Cancelled`）は各ダウンロードにつき
/// ちょうど 1 回だけ送ること。これは呼び出し側の責務であり、本トレイトの実装は
/// 重複排除を行わない。
///
/// - アプリ層では `tauri::AppHandle` を包む実装が `upscaler://download-progress`
///   へ送出する。
/// - 単体テストでは [`RecordingUpscalerDownloadEmitter`] を用いる。
pub trait UpscalerDownloadEmitter {
    /// 1 件分の取得進捗を通知する。
    fn emit(&mut self, progress: UpscalerDownloadProgress);

    /// `&mut dyn FnMut(UpscalerDownloadProgress)` を要求する関数へ渡すクロージャを返す。
    fn as_callback(&mut self) -> Box<dyn FnMut(UpscalerDownloadProgress) + '_>
    where
        Self: Sized,
    {
        Box::new(move |p: UpscalerDownloadProgress| self.emit(p))
    }
}

/// 通知された [`UpscalerDownloadProgress`] を順に蓄積するテスト用エミッタ。
#[derive(Debug, Default)]
pub struct RecordingUpscalerDownloadEmitter {
    /// 受け取った進捗を受信順に保持する。
    pub events: Vec<UpscalerDownloadProgress>,
}

impl RecordingUpscalerDownloadEmitter {
    /// 空のレコーダを生成する。
    pub fn new() -> Self {
        Self { events: Vec::new() }
    }
}

impl UpscalerDownloadEmitter for RecordingUpscalerDownloadEmitter {
    fn emit(&mut self, progress: UpscalerDownloadProgress) {
        self.events.push(progress);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dl_progress(done: u64, status: UpscalerDownloadStatus) -> UpscalerDownloadProgress {
        UpscalerDownloadProgress {
            operation_id: "op".into(),
            upscaler_id: "u".into(),
            upscaler_name: "U".into(),
            index: 1,
            count: 1,
            bytes_done: done,
            bytes_total: Some(100),
            percent: Some(done as u8),
            status,
            error: None,
        }
    }

    #[test]
    fn recording_download_emitter_collects_events_in_order() {
        let mut rec = RecordingUpscalerDownloadEmitter::new();
        rec.emit(dl_progress(10, UpscalerDownloadStatus::Downloading));
        {
            let mut cb = rec.as_callback();
            cb(dl_progress(100, UpscalerDownloadStatus::Completed));
        }
        assert_eq!(rec.events.len(), 2);
        assert_eq!(rec.events[0].bytes_done, 10);
        assert_eq!(rec.events[0].status, UpscalerDownloadStatus::Downloading);
        assert_eq!(rec.events[1].status, UpscalerDownloadStatus::Completed);
        assert_eq!(rec.events[1].percent, Some(100));
    }

    #[test]
    fn recording_emitter_collects_events_in_order() {
        let mut rec = RecordingEmitter::new();
        rec.emit(Progress {
            operation_id: "op".into(),
            done: 1,
            total: 3,
        });
        rec.emit(Progress {
            operation_id: "op".into(),
            done: 2,
            total: 3,
        });
        assert_eq!(rec.events.len(), 2);
        assert_eq!(rec.events[0].done, 1);
        assert_eq!(rec.events[1].done, 2);
        assert_eq!(rec.events[1].total, 3);
    }

    #[test]
    fn as_callback_bridges_to_fnmut_consumer() {
        // Core 関数を模した、`&mut dyn FnMut(Progress)` を受け取る消費側。
        fn drive(total: usize, progress: &mut dyn FnMut(Progress)) {
            for done in 1..=total {
                progress(Progress {
                    operation_id: "job".into(),
                    done,
                    total,
                });
            }
        }

        let mut rec = RecordingEmitter::new();
        {
            let mut cb = rec.as_callback();
            drive(3, &mut *cb);
        }
        // エミッタへ 3 件蓄積され、done が単調増加している。
        let dones: Vec<usize> = rec.events.iter().map(|p| p.done).collect();
        assert_eq!(dones, vec![1, 2, 3]);
    }

    #[test]
    fn fn_emitter_wraps_closure() {
        let mut count = 0usize;
        {
            let mut emitter = FnEmitter(|_p: Progress| count += 1);
            emitter.emit(Progress {
                operation_id: "x".into(),
                done: 1,
                total: 1,
            });
        }
        assert_eq!(count, 1);
    }

    #[test]
    fn recording_upscale_emitter_collects_events_in_order() {
        let mut rec = RecordingUpscaleEmitter::new();
        rec.emit(UpscaleProgress {
            operation_id: "op".into(),
            done: 0,
            total: 2,
            current: None,
        });
        rec.emit(UpscaleProgress {
            operation_id: "op".into(),
            done: 1,
            total: 2,
            current: Some("a.png".into()),
        });
        assert_eq!(rec.events.len(), 2);
        assert!(rec.events[0].current.is_none());
        assert_eq!(rec.events[1].done, 1);
        assert_eq!(rec.events[1].current.as_deref(), Some("a.png"));
    }

    #[test]
    fn upscale_as_callback_bridges_to_fnmut_consumer() {
        // Core 関数を模した、`&mut dyn FnMut(UpscaleProgress)` を受け取る消費側。
        fn drive(total: usize, progress: &mut dyn FnMut(UpscaleProgress)) {
            progress(UpscaleProgress {
                operation_id: "job".into(),
                done: 0,
                total,
                current: None,
            });
            for done in 1..=total {
                progress(UpscaleProgress {
                    operation_id: "job".into(),
                    done,
                    total,
                    current: Some(format!("{done}.png")),
                });
            }
        }

        let mut rec = RecordingUpscaleEmitter::new();
        {
            let mut cb = rec.as_callback();
            drive(2, &mut *cb);
        }
        let dones: Vec<usize> = rec.events.iter().map(|p| p.done).collect();
        assert_eq!(dones, vec![0, 1, 2]);
    }

    #[test]
    fn fn_upscale_emitter_wraps_closure() {
        let mut count = 0usize;
        {
            let mut emitter = FnUpscaleEmitter(|_p: UpscaleProgress| count += 1);
            emitter.emit(UpscaleProgress {
                operation_id: "x".into(),
                done: 0,
                total: 1,
                current: None,
            });
        }
        assert_eq!(count, 1);
    }
}
