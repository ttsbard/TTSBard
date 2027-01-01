//! DTOs and state enums of the ZONOS3 provider (contract §2, §6, §8.2).
//!
//! The serde representations here are mirrored field-for-field by
//! `src/ipc/zonos3Types.ts`. Fields are neither added nor renamed without a
//! contract change; the frontend treats an unknown `state` as a contract
//! error (`tts.zonos3.status.unknown`).

use serde::{Deserialize, Serialize};

/// Installation state of the package on disk (contract §2.1).
///
/// Deliberately separated from [`LoadState`]: the roadmap requires keeping the
/// "installed on disk" and "loaded into memory" states independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    Missing,
    Installing,
    Installed,
    InstalledOutdated,
    Broken,
}

/// Engine load state in memory (contract §2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadState {
    Unloaded,
    Loading,
    Loaded,
    Busy,
    Unloading,
    LoadFailed,
}

/// Terminal state of a synthesis request as reported by the runtime
/// (contract §2.3, §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Completed,
    Cancelled,
    Failed,
    Stale,
}

/// One component group of the package (`backbone`, `shared`, `heads`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Zonos3ComponentDto {
    pub group: String,
    pub version: String,
    pub present: bool,
}

/// Installed package snapshot for the models list (contract §6).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Zonos3ModelDto {
    pub package_id: String,
    /// Registry ID (`local-zonos3:<package_id>`), also the provider ID sent
    /// back to `select_tts_provider_by_id`.
    pub provider_id: String,
    pub display_name: String,
    pub language: String,
    pub install_state: InstallState,
    pub outdated: bool,
    pub components: Vec<Zonos3ComponentDto>,
    pub disk_bytes: u64,
    /// Stable failure code when the package is not intact; `None` otherwise.
    pub error_code: Option<String>,
}

/// Runtime load state exposed to the UI (contract §2.2, §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Zonos3RuntimeDto {
    pub load_state: LoadState,
    /// Request currently occupying the engine slot, if any.
    pub active_request_id: Option<u64>,
    /// Stable failure code of the last load, if it failed.
    pub error_code: Option<String>,
}

/// One imported voice of the store (contract §2.4).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Zonos3VoiceDto {
    pub voice_id: String,
    pub display_name: String,
    pub duration_seconds: f32,
    /// The stored sample is present and passes validation.
    pub available: bool,
}

/// One selectable main-model option: the stock backbone or an alternative
/// `.gguf` (kit `backbone/` folder or an external file).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Zonos3BackboneOptionDto {
    /// Stable value sent back to `select_zonos3_backbone`: empty for the
    /// stock backbone, a bare file name for a kit `.gguf`, an absolute path
    /// for an external file used in place (no copy).
    pub value: String,
    /// File stem shown in the select.
    pub display_name: String,
    /// `true` for the kit's stock backbone (the empty `value` option).
    pub stock: bool,
    pub size_bytes: u64,
}

/// Main-model (backbone) section of the status snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Zonos3BackboneDto {
    /// Stock option first, then kit `.gguf` files by name, then the external
    /// selection when it still exists.
    pub options: Vec<Zonos3BackboneOptionDto>,
    /// Persisted selection (`None` = stock backbone).
    pub selected_value: Option<String>,
    /// `true` when the persisted selection is the stock default or resolves
    /// to one of `options`; `false` means the selected file disappeared.
    pub available: bool,
}

/// Full status snapshot behind `zonos3_status` (contract §6).
///
/// The public interface must stay usable without an installed model: empty
/// voices and `install_state: missing` are valid payloads, not errors.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Zonos3StatusDto {
    pub model: Zonos3ModelDto,
    pub runtime: Zonos3RuntimeDto,
    pub voices: Vec<Zonos3VoiceDto>,
    pub selected_voice_id: Option<String>,
    /// Main-model (backbone) choices and the persisted selection.
    pub backbone: Zonos3BackboneDto,
}

/// Terminal result of a synthesis request (contract §6 examples).
///
/// Serialization rules: `error_code` is present for every state except
/// `completed`; `seed` stays `null` when generation was not reached or the
/// seed was random without recording; the audio fields exist only in the
/// `completed` payload and are omitted otherwise.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Zonos3RequestResultDto {
    pub request_id: u64,
    pub state: RequestState,
    pub voice_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    pub seed: Option<u32>,
    pub error_code: Option<String>,
}

/// Voice choice for synthesis and UI commands; tagged like `PocketVoiceInput`
/// (contract §8.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Zonos3VoiceInput {
    Import { source_path: String },
    Voice { voice_id: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const VOICE_ID: &str = "zv_01JEXA7Q8Z3M5T";
    const PACKAGE_ID: &str = "zonos3-mini";
    const PROVIDER_ID: &str = "local-zonos3:zonos3-mini";

    /// The §6 status snapshot example.
    fn sample_status() -> Zonos3StatusDto {
        Zonos3StatusDto {
            model: Zonos3ModelDto {
                package_id: PACKAGE_ID.to_string(),
                provider_id: PROVIDER_ID.to_string(),
                display_name: "ZONOS3-Mini".to_string(),
                language: "ru".to_string(),
                install_state: InstallState::Installed,
                outdated: false,
                components: vec![
                    Zonos3ComponentDto {
                        group: "backbone".to_string(),
                        version: "base-r1".to_string(),
                        present: true,
                    },
                    Zonos3ComponentDto {
                        group: "shared".to_string(),
                        version: "base-r1".to_string(),
                        present: true,
                    },
                    Zonos3ComponentDto {
                        group: "heads".to_string(),
                        version: "heads-r1".to_string(),
                        present: true,
                    },
                ],
                disk_bytes: 3_221_225_472,
                error_code: None,
            },
            runtime: Zonos3RuntimeDto {
                load_state: LoadState::Busy,
                active_request_id: Some(17),
                error_code: None,
            },
            voices: vec![Zonos3VoiceDto {
                voice_id: VOICE_ID.to_string(),
                display_name: "Мой голос".to_string(),
                duration_seconds: 6.2,
                available: true,
            }],
            selected_voice_id: Some(VOICE_ID.to_string()),
            backbone: Zonos3BackboneDto {
                options: vec![
                    Zonos3BackboneOptionDto {
                        value: String::new(),
                        display_name: "backbone-ptq".to_string(),
                        stock: true,
                        size_bytes: 663_150_624,
                    },
                    Zonos3BackboneOptionDto {
                        value: "big-l.gguf".to_string(),
                        display_name: "big-l".to_string(),
                        stock: false,
                        size_bytes: 1_310_720_000,
                    },
                ],
                selected_value: Some("big-l.gguf".to_string()),
                available: true,
            },
        }
    }

    fn assert_keys(value: &Value, expected: &[&str]) {
        let mut actual: Vec<&str> = value
            .as_object()
            .expect("serialized DTO must be an object")
            .keys()
            .map(String::as_str)
            .collect();
        actual.sort_unstable();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[test]
    fn status_snapshot_uses_contract_field_names() {
        let value = serde_json::to_value(sample_status()).unwrap();
        assert_keys(
            &value,
            &[
                "model",
                "runtime",
                "voices",
                "selected_voice_id",
                "backbone",
            ],
        );

        let model = &value["model"];
        assert_keys(
            model,
            &[
                "package_id",
                "provider_id",
                "display_name",
                "language",
                "install_state",
                "outdated",
                "components",
                "disk_bytes",
                "error_code",
            ],
        );
        assert_eq!(model["package_id"], PACKAGE_ID);
        assert_eq!(model["provider_id"], PROVIDER_ID);
        assert_eq!(model["install_state"], "installed");
        assert_eq!(model["outdated"], false);
        assert_eq!(model["disk_bytes"].as_u64(), Some(3_221_225_472));
        assert_eq!(model["error_code"], Value::Null);

        let components = model["components"].as_array().unwrap();
        let groups: Vec<&str> = components
            .iter()
            .map(|component| component["group"].as_str().unwrap())
            .collect();
        assert_eq!(groups, ["backbone", "shared", "heads"]);
        for component in components {
            assert_keys(component, &["group", "version", "present"]);
        }
        assert_eq!(components[0]["version"], "base-r1");
        assert_eq!(components[2]["version"], "heads-r1");
        assert_eq!(components[2]["present"], true);

        let runtime = &value["runtime"];
        assert_keys(runtime, &["load_state", "active_request_id", "error_code"]);
        assert_eq!(runtime["load_state"], "busy");
        assert_eq!(runtime["active_request_id"], 17);
        assert_eq!(runtime["error_code"], Value::Null);

        let voices = value["voices"].as_array().unwrap();
        assert_eq!(voices.len(), 1);
        assert_keys(
            &voices[0],
            &["voice_id", "display_name", "duration_seconds", "available"],
        );
        assert_eq!(voices[0]["voice_id"], VOICE_ID);
        assert_eq!(voices[0]["display_name"], "Мой голос");
        assert_eq!(voices[0]["available"], true);
        assert_eq!(value["selected_voice_id"], VOICE_ID);

        let backbone = &value["backbone"];
        assert_keys(backbone, &["options", "selected_value", "available"]);
        assert_eq!(backbone["available"], true);
        assert_eq!(backbone["selected_value"], "big-l.gguf");
        let options = backbone["options"].as_array().unwrap();
        assert_eq!(options.len(), 2);
        assert_keys(
            &options[0],
            &["value", "display_name", "stock", "size_bytes"],
        );
        assert_eq!(options[0]["value"], "");
        assert_eq!(options[0]["stock"], true);
        assert_eq!(options[0]["size_bytes"].as_u64(), Some(663_150_624));
        assert_eq!(options[1]["value"], "big-l.gguf");
        assert_eq!(options[1]["stock"], false);
    }

    #[test]
    fn empty_status_is_a_valid_public_payload() {
        // No installed model, no voices: the interface must not require the
        // package to be present.
        let empty = Zonos3StatusDto {
            model: Zonos3ModelDto {
                package_id: PACKAGE_ID.to_string(),
                provider_id: PROVIDER_ID.to_string(),
                display_name: "ZONOS3-Mini".to_string(),
                language: "ru".to_string(),
                install_state: InstallState::Missing,
                outdated: false,
                components: Vec::new(),
                disk_bytes: 0,
                error_code: None,
            },
            runtime: Zonos3RuntimeDto {
                load_state: LoadState::Unloaded,
                active_request_id: None,
                error_code: None,
            },
            voices: Vec::new(),
            selected_voice_id: None,
            backbone: Zonos3BackboneDto {
                options: Vec::new(),
                selected_value: None,
                available: true,
            },
        };
        let value = serde_json::to_value(empty).unwrap();
        assert_eq!(value["model"]["install_state"], "missing");
        assert_eq!(value["model"]["components"], json!([]));
        assert_eq!(value["model"]["disk_bytes"], 0);
        assert_eq!(value["runtime"]["load_state"], "unloaded");
        assert_eq!(value["runtime"]["active_request_id"], Value::Null);
        assert_eq!(value["voices"], json!([]));
        assert_eq!(value["selected_voice_id"], Value::Null);
        assert_eq!(value["backbone"]["options"], json!([]));
        assert_eq!(value["backbone"]["selected_value"], Value::Null);
        assert_eq!(value["backbone"]["available"], true);
    }

    /// The §6 completed example: audio fields present, `error_code` null,
    /// recorded seed.
    #[test]
    fn completed_result_matches_contract_example() {
        let completed = Zonos3RequestResultDto {
            request_id: 17,
            state: RequestState::Completed,
            voice_id: VOICE_ID.to_string(),
            sample_rate: Some(44100),
            channels: Some(1),
            duration_seconds: Some(4.81),
            seed: Some(42),
            error_code: None,
        };
        let value = serde_json::to_value(completed).unwrap();
        assert_keys(
            &value,
            &[
                "request_id",
                "state",
                "voice_id",
                "sample_rate",
                "channels",
                "duration_seconds",
                "seed",
                "error_code",
            ],
        );
        assert_eq!(value["request_id"], 17);
        assert_eq!(value["state"], "completed");
        assert_eq!(value["voice_id"], VOICE_ID);
        assert_eq!(value["sample_rate"], 44100);
        assert_eq!(value["channels"], 1);
        assert_eq!(value["duration_seconds"], 4.81);
        assert_eq!(value["seed"], 42);
        assert_eq!(value["error_code"], Value::Null);
    }

    /// Non-completed states carry `error_code`, keep `seed` null unless the
    /// generation actually ran, and omit the audio fields entirely (§6).
    #[test]
    fn non_completed_results_follow_contract_rules() {
        let cases = [
            (
                Zonos3RequestResultDto {
                    request_id: 18,
                    state: RequestState::Cancelled,
                    voice_id: VOICE_ID.to_string(),
                    sample_rate: None,
                    channels: None,
                    duration_seconds: None,
                    seed: None,
                    error_code: Some("zonos3.cancelled".to_string()),
                },
                "zonos3.cancelled",
            ),
            (
                Zonos3RequestResultDto {
                    request_id: 19,
                    state: RequestState::Failed,
                    voice_id: VOICE_ID.to_string(),
                    sample_rate: None,
                    channels: None,
                    duration_seconds: None,
                    seed: Some(42),
                    error_code: Some("zonos3.generation_failed".to_string()),
                },
                "zonos3.generation_failed",
            ),
            (
                Zonos3RequestResultDto {
                    request_id: 12,
                    state: RequestState::Stale,
                    voice_id: VOICE_ID.to_string(),
                    sample_rate: None,
                    channels: None,
                    duration_seconds: None,
                    seed: None,
                    error_code: Some("zonos3.stale_request".to_string()),
                },
                "zonos3.stale_request",
            ),
        ];
        for (result, expected_code) in cases {
            let value = serde_json::to_value(&result).unwrap();
            assert_eq!(value["error_code"], expected_code);
            assert_eq!(
                value.get("sample_rate"),
                None,
                "audio fields must be omitted outside completed"
            );
            assert_eq!(value.get("channels"), None);
            assert_eq!(value.get("duration_seconds"), None);
            match result.seed {
                Some(seed) => assert_eq!(value["seed"], seed),
                None => assert_eq!(value["seed"], Value::Null),
            }
        }
    }

    #[test]
    fn states_serialize_snake_case_and_reject_unknown_values() {
        assert_eq!(
            serde_json::to_value(InstallState::InstalledOutdated).unwrap(),
            "installed_outdated"
        );
        assert_eq!(
            serde_json::to_value(InstallState::Broken).unwrap(),
            "broken"
        );
        assert_eq!(
            serde_json::to_value(LoadState::LoadFailed).unwrap(),
            "load_failed"
        );
        assert_eq!(
            serde_json::to_value(LoadState::Unloading).unwrap(),
            "unloading"
        );
        assert_eq!(serde_json::to_value(RequestState::Stale).unwrap(), "stale");

        // The frontend treats an unknown state as a contract error; serde must
        // reject it symmetrically on the backend.
        assert!(serde_json::from_value::<RequestState>(json!("woke")).is_err());
        assert!(serde_json::from_value::<InstallState>(json!("installed")).is_ok());
    }

    #[test]
    fn voice_input_round_trip_keeps_pocket_style_tags() {
        let imported: Zonos3VoiceInput =
            serde_json::from_value(json!({"kind": "import", "source_path": "C:\\a.wav"})).unwrap();
        assert_eq!(
            imported,
            Zonos3VoiceInput::Import {
                source_path: "C:\\a.wav".to_string()
            }
        );
        assert_eq!(
            serde_json::to_value(&imported).unwrap(),
            json!({"kind": "import", "source_path": "C:\\a.wav"})
        );

        let chosen: Zonos3VoiceInput =
            serde_json::from_value(json!({"kind": "voice", "voice_id": VOICE_ID})).unwrap();
        assert_eq!(
            chosen,
            Zonos3VoiceInput::Voice {
                voice_id: VOICE_ID.to_string()
            }
        );
        assert_eq!(
            serde_json::to_value(&chosen).unwrap(),
            json!({"kind": "voice", "voice_id": VOICE_ID})
        );
    }
}
