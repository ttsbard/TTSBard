//! Native ZONOS3-Mini provider (ROADMAP-155).
//!
//! Local voice cloning through the in-process `zonos3` FFI: Windows x64, CPU,
//! Russian language, one active synthesis per engine. Module layout follows
//! the shared contract (`.work/ai/2026-12-31-zonos3/contract.md`):
//!
//! * [`types`] — DTOs and state enums mirrored by `src/ipc/zonos3Types.ts`;
//! * [`models`] — package discovery, mandatory files, component versions (005);
//! * [`native`] — the real `zonos3-rs` adapter, only under the
//!   `zonos3-native` feature (006);
//! * [`voices`] — imported WAV voice storage (012);
//! * [`runtime`] — engine lifecycle, request slot, late PCM (013/006);
//! * [`text`] — Russian text preparation (014).
//!
//! Task 011 lands the shared types and error codes only; the body modules stay
//! empty until their owning tasks fill them in. The provider itself and the
//! working IPC commands are registered later (016/006).

// The module tree is wired ahead of tasks 005/006/012/013/014; until their
// bodies land most of this API has no in-crate callers. Narrow or remove this
// allow when the bodies arrive.
#![allow(dead_code)]

pub mod models;
#[cfg(feature = "zonos3-native")]
pub mod native;
pub mod provider;
pub mod runtime;
pub mod text;
pub mod types;
pub mod voices;

/// A stable, machine-readable failure code for the UI contract (§5.1).
///
/// Codes are deliberately independent from user-facing text: the frontend
/// localizes them, while logs retain the internal cause. The serialized form
/// (`as_str`) is mirrored by `ZONOS3_ERROR_CODES` in `src/ipc/zonos3Types.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Zonos3ErrorCode {
    ModelNotInstalled,
    ModelIncomplete,
    LoadFailed,
    NativeUnavailable,
    DownloadFailed,
    HashMismatch,
    DiskFull,
    Cancelled,
    VoiceMissing,
    VoiceInvalidWav,
    VoiceNotFound,
    VoicePersistenceFailed,
    GenerationFailed,
    RuntimeFailed,
    TextInvalid,
    Busy,
    StaleRequest,
    Unsupported,
}

impl Zonos3ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Zonos3ErrorCode::ModelNotInstalled => "zonos3.model_not_installed",
            Zonos3ErrorCode::ModelIncomplete => "zonos3.model_incomplete",
            Zonos3ErrorCode::LoadFailed => "zonos3.load_failed",
            Zonos3ErrorCode::NativeUnavailable => "zonos3.native_unavailable",
            Zonos3ErrorCode::DownloadFailed => "zonos3.download_failed",
            Zonos3ErrorCode::HashMismatch => "zonos3.hash_mismatch",
            Zonos3ErrorCode::DiskFull => "zonos3.disk_full",
            Zonos3ErrorCode::Cancelled => "zonos3.cancelled",
            Zonos3ErrorCode::VoiceMissing => "zonos3.voice_missing",
            Zonos3ErrorCode::VoiceInvalidWav => "zonos3.voice_invalid_wav",
            Zonos3ErrorCode::VoiceNotFound => "zonos3.voice_not_found",
            Zonos3ErrorCode::VoicePersistenceFailed => "zonos3.voice_persistence_failed",
            Zonos3ErrorCode::GenerationFailed => "zonos3.generation_failed",
            Zonos3ErrorCode::RuntimeFailed => "zonos3.runtime_failed",
            Zonos3ErrorCode::TextInvalid => "zonos3.text_invalid",
            Zonos3ErrorCode::Busy => "zonos3.busy",
            Zonos3ErrorCode::StaleRequest => "zonos3.stale_request",
            Zonos3ErrorCode::Unsupported => "zonos3.unsupported",
        }
    }

    /// Parse a serialized §5.1 code back into the enum (`None` for unknown
    /// strings). Used at the IPC boundary and by the provider to restore the
    /// typed code from a runtime result.
    pub fn from_code_str(code: &str) -> Option<Self> {
        Some(match code {
            "zonos3.model_not_installed" => Zonos3ErrorCode::ModelNotInstalled,
            "zonos3.model_incomplete" => Zonos3ErrorCode::ModelIncomplete,
            "zonos3.load_failed" => Zonos3ErrorCode::LoadFailed,
            "zonos3.native_unavailable" => Zonos3ErrorCode::NativeUnavailable,
            "zonos3.download_failed" => Zonos3ErrorCode::DownloadFailed,
            "zonos3.hash_mismatch" => Zonos3ErrorCode::HashMismatch,
            "zonos3.disk_full" => Zonos3ErrorCode::DiskFull,
            "zonos3.cancelled" => Zonos3ErrorCode::Cancelled,
            "zonos3.voice_missing" => Zonos3ErrorCode::VoiceMissing,
            "zonos3.voice_invalid_wav" => Zonos3ErrorCode::VoiceInvalidWav,
            "zonos3.voice_not_found" => Zonos3ErrorCode::VoiceNotFound,
            "zonos3.voice_persistence_failed" => Zonos3ErrorCode::VoicePersistenceFailed,
            "zonos3.generation_failed" => Zonos3ErrorCode::GenerationFailed,
            "zonos3.runtime_failed" => Zonos3ErrorCode::RuntimeFailed,
            "zonos3.text_invalid" => Zonos3ErrorCode::TextInvalid,
            "zonos3.busy" => Zonos3ErrorCode::Busy,
            "zonos3.stale_request" => Zonos3ErrorCode::StaleRequest,
            "zonos3.unsupported" => Zonos3ErrorCode::Unsupported,
            _ => return None,
        })
    }
}

/// Runtime failure with a stable code and an internal detail.
///
/// Follows the `PocketError` pattern: [`Self::message`] is a short, safe
/// fallback for non-UI callers, [`Self::detail`] keeps paths and engine text
/// for logs only. The `From<&zonos3::Error>` mapping of contract §5.1 arrives
/// with task 006, when the `zonos3` crate becomes a dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zonos3Error {
    code: Zonos3ErrorCode,
    detail: String,
}

impl Zonos3Error {
    pub fn new(code: Zonos3ErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    pub fn code(&self) -> Zonos3ErrorCode {
        self.code
    }

    /// Internal detail for logs. It may contain paths or engine text and must
    /// never be serialized to the UI.
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// User-facing fallback message. The frontend prefers its own localized
    /// text for [`Self::code`]; this text is used by diagnostics and non-UI
    /// callers, so it never carries a filesystem path.
    pub fn message(&self) -> String {
        match self.code {
            Zonos3ErrorCode::ModelNotInstalled => {
                "Модель ZONOS3 не установлена. Установите комплект модели.".to_string()
            }
            Zonos3ErrorCode::ModelIncomplete => {
                "Комплект ZONOS3 неполный или повреждён. Переустановите модель.".to_string()
            }
            Zonos3ErrorCode::LoadFailed => {
                "Не удалось загрузить модель ZONOS3. Проверьте файлы комплекта.".to_string()
            }
            Zonos3ErrorCode::NativeUnavailable => {
                "Нативный движок ZONOS3 ещё не подключён в этой сборке.".to_string()
            }
            Zonos3ErrorCode::DownloadFailed => {
                "Не удалось скачать модель ZONOS3. Проверьте сеть и повторите.".to_string()
            }
            Zonos3ErrorCode::HashMismatch => {
                "Файл модели не совпал с каталогом. Переустановите модель.".to_string()
            }
            Zonos3ErrorCode::DiskFull => {
                "Недостаточно места на диске для установки модели.".to_string()
            }
            Zonos3ErrorCode::Cancelled => "Операция ZONOS3 отменена.".to_string(),
            Zonos3ErrorCode::VoiceMissing => {
                "Выбранный голос ZONOS3 недоступен. Выберите голос заново.".to_string()
            }
            Zonos3ErrorCode::VoiceInvalidWav => {
                "Файл голоса не подходит: нужен mono WAV 44.1 или 16 кГц, 16-bit или f32."
                    .to_string()
            }
            Zonos3ErrorCode::VoiceNotFound => "Голос ZONOS3 не найден.".to_string(),
            Zonos3ErrorCode::VoicePersistenceFailed => {
                "Не удалось сохранить хранилище голосов ZONOS3.".to_string()
            }
            Zonos3ErrorCode::GenerationFailed => {
                "Синтез ZONOS3 завершился ошибкой. Попробуйте ещё раз.".to_string()
            }
            Zonos3ErrorCode::RuntimeFailed => {
                "Движок ZONOS3 вернул ошибку. Попробуйте ещё раз.".to_string()
            }
            Zonos3ErrorCode::TextInvalid => "Текст не подходит для синтеза ZONOS3.".to_string(),
            Zonos3ErrorCode::Busy => {
                "Движок ZONOS3 занят. Дождитесь завершения текущей операции.".to_string()
            }
            Zonos3ErrorCode::StaleRequest => "Запрос ZONOS3 устарел и был отброшен.".to_string(),
            Zonos3ErrorCode::Unsupported => {
                "Эта операция ZONOS3 пока не поддерживается.".to_string()
            }
        }
    }
}

impl std::fmt::Display for Zonos3Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.detail)
    }
}

impl std::error::Error for Zonos3Error {}

impl From<Zonos3ErrorCode> for Zonos3Error {
    fn from(code: Zonos3ErrorCode) -> Self {
        Self {
            code,
            detail: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract §5.1, in table order.
    const CONTRACT_CODES: [(&str, Zonos3ErrorCode); 18] = [
        (
            "zonos3.model_not_installed",
            Zonos3ErrorCode::ModelNotInstalled,
        ),
        ("zonos3.model_incomplete", Zonos3ErrorCode::ModelIncomplete),
        ("zonos3.load_failed", Zonos3ErrorCode::LoadFailed),
        (
            "zonos3.native_unavailable",
            Zonos3ErrorCode::NativeUnavailable,
        ),
        ("zonos3.download_failed", Zonos3ErrorCode::DownloadFailed),
        ("zonos3.hash_mismatch", Zonos3ErrorCode::HashMismatch),
        ("zonos3.disk_full", Zonos3ErrorCode::DiskFull),
        ("zonos3.cancelled", Zonos3ErrorCode::Cancelled),
        ("zonos3.voice_missing", Zonos3ErrorCode::VoiceMissing),
        ("zonos3.voice_invalid_wav", Zonos3ErrorCode::VoiceInvalidWav),
        ("zonos3.voice_not_found", Zonos3ErrorCode::VoiceNotFound),
        (
            "zonos3.voice_persistence_failed",
            Zonos3ErrorCode::VoicePersistenceFailed,
        ),
        (
            "zonos3.generation_failed",
            Zonos3ErrorCode::GenerationFailed,
        ),
        ("zonos3.runtime_failed", Zonos3ErrorCode::RuntimeFailed),
        ("zonos3.text_invalid", Zonos3ErrorCode::TextInvalid),
        ("zonos3.busy", Zonos3ErrorCode::Busy),
        ("zonos3.stale_request", Zonos3ErrorCode::StaleRequest),
        ("zonos3.unsupported", Zonos3ErrorCode::Unsupported),
    ];

    #[test]
    fn error_codes_match_contract_section_5_1() {
        for (expected, code) in CONTRACT_CODES {
            assert_eq!(code.as_str(), expected);
        }
        let serialized: Vec<&str> = CONTRACT_CODES
            .iter()
            .map(|(_, code)| code.as_str())
            .collect();
        let mut unique = serialized.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), serialized.len(), "codes must stay unique");
        assert!(serialized
            .iter()
            .all(|code| code.starts_with("zonos3.") && code.matches('.').count() == 1));
    }

    #[test]
    fn messages_are_short_and_path_free() {
        for (_, code) in CONTRACT_CODES {
            let detail = "C:\\Users\\someone\\models\\backbone-ptq.gguf: internal cause";
            let error = Zonos3Error::new(code, detail);
            let message = error.message();
            assert!(!message.is_empty());
            assert!(
                !message.contains(detail),
                "message must never leak the detail: {message}"
            );
            assert!(
                !message.contains('/') && !message.contains('\\'),
                "message must not carry a path: {message}"
            );
            assert_eq!(error.code(), code);
            assert_eq!(error.detail(), detail);
        }
    }

    #[test]
    fn display_and_from_code_keep_stable_shape() {
        let error = Zonos3Error::from(Zonos3ErrorCode::Busy);
        assert_eq!(error.code(), Zonos3ErrorCode::Busy);
        assert_eq!(error.detail(), "");
        assert_eq!(error.to_string(), "zonos3.busy: ");

        let error = Zonos3Error::new(Zonos3ErrorCode::StaleRequest, "slot replayed");
        assert_eq!(error.to_string(), "zonos3.stale_request: slot replayed");
    }

    /// The string form round-trips through `from_code_str`; unknown codes
    /// stay `None` so the IPC boundary never invents a code.
    #[test]
    fn code_strings_round_trip_through_from_code_str() {
        for (_, code) in CONTRACT_CODES {
            assert_eq!(Zonos3ErrorCode::from_code_str(code.as_str()), Some(code));
        }
        assert_eq!(Zonos3ErrorCode::from_code_str("zonos3.nope"), None);
        assert_eq!(Zonos3ErrorCode::from_code_str("pocket.cancelled"), None);
        assert_eq!(Zonos3ErrorCode::from_code_str(""), None);
    }
}
