//! アップスケーラーの固定カタログと検証（upscaler-model-management）。
//!
//! - `builtin_upscaler_catalog`: 定義順固定のカタログ（Builtin 3 件 → Downloadable 6 件）。
//! - `validate_upscaler_catalog`: 候補列の検証と識別子の一意化
//!   （`model_service::validate_catalog` と同方式）。
//!
//! `ModelVariant` には依存せず、`models.rs` の `UpscalerVariant` 系の型だけを使う。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::logic::natural_order::natural_cmp;
use crate::models::{UpscalerKind, UpscalerPresence, UpscalerSource, UpscalerVariant};
use crate::services::model_service;

/// 倍率 1 を許す唯一の識別子（None）。
const NONE_ID: &str = "none";

fn builtin(id: &str, display_name: &str, scale: u32) -> UpscalerVariant {
    UpscalerVariant {
        id: id.to_string(),
        display_name: display_name.to_string(),
        scale,
        kind: UpscalerKind::Builtin,
    }
}

fn downloadable(
    id: &str,
    display_name: &str,
    scale: u32,
    url: &str,
    sha256: &str,
) -> UpscalerVariant {
    let file_name = url.rsplit('/').next().unwrap_or_default().to_string();
    UpscalerVariant {
        id: id.to_string(),
        display_name: display_name.to_string(),
        scale,
        kind: UpscalerKind::Downloadable {
            source: UpscalerSource {
                url: url.to_string(),
                file_name,
                sha256: sha256.to_string(),
            },
        },
    }
}

/// Pinned_Revision 付きの Hugging Face 取得元 URL を組み立てる。
macro_rules! hf_url {
    ($repo:literal, $commit:literal, $file:literal) => {
        concat!(
            "https://huggingface.co/",
            $repo,
            "/resolve/",
            $commit,
            "/",
            $file
        )
    };
}

/// 組み込みカタログ（定義順固定）。validate 済みの結果を返す。
pub fn builtin_upscaler_catalog() -> Vec<UpscalerVariant> {
    let candidates = vec![
        builtin("none", "None", 1),
        builtin("lanczos", "Lanczos", 4),
        builtin("nearest", "Nearest", 4),
        downloadable(
            "r-esrgan-general-4xv3",
            "R-ESRGAN General 4xV3",
            4,
            hf_url!(
                "skillsafe-ai/realesr-general-x4v3",
                "042a40bc4c918349ad3e2e607a68ae509a4c27b5",
                "model.onnx"
            ),
            "a946f7a9397021b9b6b7e71df3d2821b04cc09ff244423b7ca79cb191ce4a00e",
        ),
        downloadable(
            "r-esrgan-animevideo",
            "R-ESRGAN AnimeVideo",
            4,
            hf_url!(
                "skillsafe-ai/realesr-animevideov3",
                "185e9142d439d17e3fb99395600fb7d08af09de5",
                "model.onnx"
            ),
            "78baa685a1a92cac6e14ab2af2a8ad0ef56fa48629563b1414e3a7acc54d86e2",
        ),
        downloadable(
            "r-esrgan-4x-plus",
            "R-ESRGAN 4x+",
            4,
            hf_url!(
                "skillsafe-ai/realesrgan-x4plus",
                "107475e49b7d46412cc966481efccc3500955801",
                "model.onnx"
            ),
            "4851ec156207d271f5328605d0582eeb851e656227da8aca093ced9e60789291",
        ),
        downloadable(
            "r-esrgan-4x-plus-anime6b",
            "R-ESRGAN 4x+ Anime6B",
            4,
            hf_url!(
                "skillsafe-ai/realesrgan-x4plus-anime-6b",
                "c001be50fae1c7a2bae8b2b4dec5e6fcbdbcca96",
                "model.onnx"
            ),
            "9a029dae374b2cd4c3eb2dbbed857e22e6d785687c767aa12828e7356b9fb378",
        ),
        downloadable(
            "r-esrgan-2x-plus",
            "R-ESRGAN 2x+",
            2,
            hf_url!(
                "skillsafe-ai/realesrgan-x2plus",
                "8166b63ed4baafea3c2867a01050c6af919527d7",
                "model.onnx"
            ),
            "7eb5e9eb507df603c0c04b49b23c86a362e0a01575bfbbac891d970f9c331888",
        ),
        downloadable(
            "swinir-4x",
            "SwinIR 4x",
            4,
            hf_url!(
                "Heliosoph/swinir-onnx",
                "a4a77e2c33c32cfa4f39953b2aa87afec7f34aef",
                "swinir_realsr_x4.onnx"
            ),
            "5505e2d8baceac077a0978cdad5174f4d1eba28dcd417607aed6a4fcd271fae3",
        ),
    ];
    validate_upscaler_catalog(candidates).0
}

/// 64 桁の小文字 16 進数か。
fn is_lower_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 1 件が検証規則を満たすか。
fn is_valid(v: &UpscalerVariant) -> bool {
    if v.id.trim().is_empty() || v.display_name.trim().is_empty() {
        return false;
    }
    // 倍率: none のみ 1、それ以外は 2..=4。
    let scale_ok = if v.id == NONE_ID {
        v.scale == 1
    } else {
        (2..=4).contains(&v.scale)
    };
    if !scale_ok {
        return false;
    }
    match &v.kind {
        UpscalerKind::Builtin => true,
        UpscalerKind::Downloadable { source } => {
            let name = source.file_name.trim();
            source.url.starts_with("https://")
                && !name.is_empty()
                && !source.file_name.contains(['/', '\\'])
                && name != "."
                && name != ".."
                && is_lower_hex64(&source.sha256)
        }
    }
}

/// 候補列を検証し `(登録, 除外)` に分割する純粋関数。
///
/// 除外: id / 表示名が trim 後に空、倍率規則違反、Downloadable の source 不備
/// （非 https の URL、保存名が空またはパス区切りを含む）。
/// 登録側の重複 id は `-2`, `-3`, ... の接尾辞で一意化する。
pub fn validate_upscaler_catalog(
    candidates: Vec<UpscalerVariant>,
) -> (Vec<UpscalerVariant>, Vec<UpscalerVariant>) {
    let mut registered: Vec<UpscalerVariant> = Vec::new();
    let mut excluded: Vec<UpscalerVariant> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    for candidate in candidates {
        if !is_valid(&candidate) {
            excluded.push(candidate);
            continue;
        }
        let mut variant = candidate;
        if used_ids.contains(&variant.id) {
            let base = variant.id.clone();
            let mut suffix = 2usize;
            let mut unique = format!("{base}-{suffix}");
            while used_ids.contains(&unique) {
                suffix += 1;
                unique = format!("{base}-{suffix}");
            }
            variant.id = unique;
        }
        used_ids.insert(variant.id.clone());
        registered.push(variant);
    }

    (registered, excluded)
}

/// 重みファイルの保存先 `<Model_Dir>/upscaler/<id>/<file_name>`。Builtin は `None`。
pub fn upscaler_weight_path(base_dir: &Path, v: &UpscalerVariant) -> Option<PathBuf> {
    match &v.kind {
        UpscalerKind::Builtin => None,
        UpscalerKind::Downloadable { source } => Some(
            model_service::resolve_model_dir(base_dir)
                .join("upscaler")
                .join(&v.id)
                .join(&source.file_name),
        ),
    }
}

/// 重みファイルのメタ情報（判定に必要な最小限）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeightMeta {
    pub is_file: bool,
    pub len: u64,
}

/// 重みの取得状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeightState {
    Present,
    NotPresent { check_error: Option<String> },
}

/// メタ情報取得結果から取得状態を判定する純粋関数。
pub fn classify_weight(meta: std::io::Result<WeightMeta>) -> WeightState {
    match meta {
        Ok(m) if m.is_file && m.len >= 1 => WeightState::Present,
        Ok(_) => WeightState::NotPresent { check_error: None },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            WeightState::NotPresent { check_error: None }
        }
        Err(e) => WeightState::NotPresent {
            check_error: Some(e.to_string()),
        },
    }
}

/// カタログ各件の取得状態を定義順・同件数で返す。
pub fn upscaler_catalog_presence(
    base_dir: &Path,
    catalog: &[UpscalerVariant],
) -> Vec<UpscalerPresence> {
    catalog
        .iter()
        .map(|v| {
            let (present, check_error) = match upscaler_weight_path(base_dir, v) {
                None => (true, None),
                Some(path) => {
                    let meta = std::fs::metadata(&path).map(|m| WeightMeta {
                        is_file: m.is_file(),
                        len: m.len(),
                    });
                    match classify_weight(meta) {
                        WeightState::Present => (true, None),
                        WeightState::NotPresent { check_error } => (false, check_error),
                    }
                }
            };
            UpscalerPresence {
                variant: v.clone(),
                present,
                check_error,
            }
        })
        .collect()
}

/// 選択肢の並び順（表示名の自然順、同順位は id）。id 列を返す。
pub fn selection_order(catalog: &[UpscalerVariant]) -> Vec<String> {
    let mut items: Vec<&UpscalerVariant> = catalog.iter().collect();
    items.sort_by(|a, b| {
        natural_cmp(&a.display_name, &b.display_name).then_with(|| a.id.cmp(&b.id))
    });
    items.into_iter().map(|v| v.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_builtin_and_file_states() {
        let dir = tempfile::tempdir().unwrap();
        let cat = builtin_upscaler_catalog();
        // Model_Dir 不在: Builtin のみ present。
        let p = upscaler_catalog_presence(dir.path(), &cat);
        assert_eq!(p.len(), cat.len());
        for (e, v) in p.iter().zip(&cat) {
            assert_eq!(&e.variant, v);
            assert_eq!(e.present, v.kind == UpscalerKind::Builtin);
            assert_eq!(e.check_error, None);
        }
        // 0 バイト / 1 バイト / ディレクトリ。
        let dl: Vec<&UpscalerVariant> = cat
            .iter()
            .filter(|v| v.kind != UpscalerKind::Builtin)
            .collect();
        let p0 = upscaler_weight_path(dir.path(), dl[0]).unwrap();
        std::fs::create_dir_all(p0.parent().unwrap()).unwrap();
        std::fs::write(&p0, b"").unwrap();
        let p1 = upscaler_weight_path(dir.path(), dl[1]).unwrap();
        std::fs::create_dir_all(p1.parent().unwrap()).unwrap();
        std::fs::write(&p1, b"x").unwrap();
        let p2 = upscaler_weight_path(dir.path(), dl[2]).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        let p = upscaler_catalog_presence(dir.path(), &cat);
        let get = |id: &str| p.iter().find(|e| e.variant.id == id).unwrap();
        assert!(!get(&dl[0].id).present);
        assert!(get(&dl[1].id).present);
        assert!(!get(&dl[2].id).present);
        assert!(p.iter().all(|e| e.check_error.is_none()));
    }

    #[test]
    fn classify_weight_cases() {
        let m = |is_file, len| Ok(WeightMeta { is_file, len });
        assert_eq!(classify_weight(m(true, 1)), WeightState::Present);
        assert_eq!(
            classify_weight(m(true, 0)),
            WeightState::NotPresent { check_error: None }
        );
        assert_eq!(
            classify_weight(m(false, 9)),
            WeightState::NotPresent { check_error: None }
        );
        let nf = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(
            classify_weight(Err(nf)),
            WeightState::NotPresent { check_error: None }
        );
        let pd = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(
            classify_weight(Err(pd)),
            WeightState::NotPresent {
                check_error: Some(_)
            }
        ));
    }

    #[test]
    fn selection_order_is_deterministic_and_natural() {
        assert!(selection_order(&[]).is_empty());
        let cat = vec![
            builtin("b", "X10", 2),
            builtin("a", "x2", 2),
            builtin("d", "Same", 2),
            builtin("c", "same", 2),
        ];
        let order = selection_order(&cat);
        assert_eq!(order, ["c", "d", "a", "b"]);
        let mut rev = cat.clone();
        rev.reverse();
        assert_eq!(selection_order(&rev), order);
    }

    #[test]
    fn builtin_catalog_has_expected_order() {
        let ids: Vec<String> = builtin_upscaler_catalog()
            .into_iter()
            .map(|v| v.id)
            .collect();
        assert_eq!(
            ids,
            [
                "none",
                "lanczos",
                "nearest",
                "r-esrgan-general-4xv3",
                "r-esrgan-animevideo",
                "r-esrgan-4x-plus",
                "r-esrgan-4x-plus-anime6b",
                "r-esrgan-2x-plus",
                "swinir-4x",
            ]
        );
    }

    #[test]
    fn builtin_catalog_kinds_and_swinir_file() {
        let cat = builtin_upscaler_catalog();
        assert_eq!(
            cat.iter()
                .filter(|v| v.kind == UpscalerKind::Builtin)
                .count(),
            3
        );
        let swin = cat.iter().find(|v| v.id == "swinir-4x").unwrap();
        match &swin.kind {
            UpscalerKind::Downloadable { source } => {
                assert_eq!(source.file_name, "swinir_realsr_x4.onnx")
            }
            _ => panic!("swinir must be downloadable"),
        }
        assert!(cat.iter().all(|v| v.id != "esrgan-4x"));
    }

    #[test]
    fn builtin_catalog_downloadable_sha256_is_lower_hex64_and_unique() {
        let mut seen = HashSet::new();
        for v in builtin_upscaler_catalog() {
            if let UpscalerKind::Downloadable { source } = &v.kind {
                assert!(is_lower_hex64(&source.sha256), "{}", v.id);
                assert!(seen.insert(source.sha256.clone()), "{}", v.id);
                // 保存名に fp16 を含まない。
                assert!(!source.file_name.to_lowercase().contains("fp16"));
                // Pinned_Revision（40 桁のコミット）を含む。
                let commit = source.url.split("/resolve/").nth(1).unwrap();
                let commit = commit.split('/').next().unwrap();
                assert_eq!(commit.len(), 40, "{}", v.id);
            }
        }
        assert_eq!(seen.len(), 6);
    }

    #[test]
    fn builtin_catalog_file_names_follow_url_tail() {
        for v in builtin_upscaler_catalog() {
            if let UpscalerKind::Downloadable { source } = &v.kind {
                let expected = if v.id == "swinir-4x" {
                    "swinir_realsr_x4.onnx"
                } else {
                    "model.onnx"
                };
                assert_eq!(source.file_name, expected, "{}", v.id);
            }
        }
    }

    #[test]
    fn validate_excludes_invalid_sha256() {
        let ok = "a".repeat(64);
        let bad = [
            "".to_string(),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(64),
            "g".repeat(64),
        ];
        let good = downloadable("g", "G", 4, "https://example.com/g.onnx", &ok);
        let mut cands = vec![good];
        for (i, b) in bad.iter().enumerate() {
            cands.push(downloadable(
                &format!("b{i}"),
                "B",
                4,
                "https://example.com/b.onnx",
                b,
            ));
        }
        let (reg, exc) = validate_upscaler_catalog(cands);
        assert_eq!(reg.len(), 1);
        assert_eq!(exc.len(), bad.len());
    }

    #[test]
    fn presence_is_false_when_only_pth_exists() {
        let dir = tempfile::tempdir().unwrap();
        let cat = builtin_upscaler_catalog();
        let v = cat.iter().find(|v| v.id == "r-esrgan-4x-plus").unwrap();
        let onnx = upscaler_weight_path(dir.path(), v).unwrap();
        let folder = onnx.parent().unwrap();
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("RealESRGAN_x4plus.pth"), b"legacy").unwrap();
        let p = upscaler_catalog_presence(dir.path(), &cat);
        let e = p.iter().find(|e| e.variant.id == v.id).unwrap();
        assert!(!e.present);
        assert_eq!(e.check_error, None);
    }

    #[test]
    fn builtin_catalog_first_three_are_builtin_rest_downloadable() {
        let cat = builtin_upscaler_catalog();
        assert_eq!(cat.len(), 9);
        assert!(cat[..3].iter().all(|v| v.kind == UpscalerKind::Builtin));
        assert!(cat[3..]
            .iter()
            .all(|v| matches!(v.kind, UpscalerKind::Downloadable { .. })));
    }

    #[test]
    fn builtin_catalog_display_names_and_scales() {
        let got: Vec<(String, u32)> = builtin_upscaler_catalog()
            .into_iter()
            .map(|v| (v.display_name, v.scale))
            .collect();
        let expected = [
            ("None", 1),
            ("Lanczos", 4),
            ("Nearest", 4),
            ("R-ESRGAN General 4xV3", 4),
            ("R-ESRGAN AnimeVideo", 4),
            ("R-ESRGAN 4x+", 4),
            ("R-ESRGAN 4x+ Anime6B", 4),
            ("R-ESRGAN 2x+", 2),
            ("SwinIR 4x", 4),
        ];
        assert_eq!(got.len(), expected.len());
        for (g, e) in got.iter().zip(expected.iter()) {
            assert_eq!((g.0.as_str(), g.1), *e);
        }
    }

    #[test]
    fn builtin_catalog_downloadable_urls_https_and_file_name_matches() {
        for v in builtin_upscaler_catalog() {
            if let UpscalerKind::Downloadable { source } = &v.kind {
                assert!(source.url.starts_with("https://"), "{}", v.id);
                assert!(!source.file_name.is_empty(), "{}", v.id);
                assert_eq!(source.url.rsplit('/').next().unwrap(), source.file_name);
            }
        }
    }

    #[test]
    fn classify_weight_other_error_message_is_kept() {
        let e = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied!");
        match classify_weight(Err(e)) {
            WeightState::NotPresent {
                check_error: Some(msg),
            } => {
                assert!(msg.contains("denied!"))
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn validate_excludes_invalid_and_uniquifies() {
        let mut bad_scale = builtin("x", "X", 1);
        let mut dup1 = builtin("a", "A", 2);
        let dup2 = builtin("a", "A2", 3);
        let dup3 = builtin("a", "A3", 4);
        let http = downloadable("h", "H", 4, "http://example.com/h.pth", &"a".repeat(64));
        let sep = UpscalerVariant {
            id: "s".into(),
            display_name: "S".into(),
            scale: 4,
            kind: UpscalerKind::Downloadable {
                source: UpscalerSource {
                    url: "https://example.com/s.pth".into(),
                    file_name: "a/b.pth".into(),
                    sha256: "a".repeat(64),
                },
            },
        };
        let blank = builtin("  ", "B", 2);
        dup1.display_name = "A1".into();
        bad_scale.scale = 1;
        let (reg, exc) =
            validate_upscaler_catalog(vec![bad_scale, dup1, dup2, dup3, http, sep, blank]);
        let ids: Vec<&str> = reg.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["a", "a-2", "a-3"]);
        assert_eq!(exc.len(), 4);
    }
}
