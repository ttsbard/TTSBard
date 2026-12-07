use crate::config::DEFAULT_TTS_TIMEOUT_SECS;
use crate::events::EventSender;
use crate::secret_log;
use crate::tts::engine::TtsEngine;
use crate::tts::proxy_utils;
use async_trait::async_trait;
use base64::Engine;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::debug;

/// Модель голоса из Fish Audio API
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VoiceModel {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub cover_image: Option<String>,
    pub languages: Vec<String>,
    pub author_nickname: Option<String>,
}

/// Ответ API со списком моделей
#[derive(Debug, Serialize, Deserialize)]
struct ListModelsResponse {
    total: i32,
    items: Vec<ModelEntity>,
}

/// Сущность модели из API Fish Audio
#[derive(Debug, Serialize, Deserialize)]
struct ModelEntity {
    #[serde(rename = "_id")]
    id: String,
    title: String,
    description: Option<String>,
    cover_image: Option<String>,
    languages: Vec<String>,
    author: Option<Author>,
    #[serde(default)]
    like_count: i32,
    #[serde(default)]
    state: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Author {
    nickname: Option<String>,
}

impl From<ModelEntity> for VoiceModel {
    fn from(entity: ModelEntity) -> Self {
        Self {
            id: entity.id,
            title: entity.title,
            description: entity.description,
            cover_image: entity.cover_image,
            languages: entity.languages,
            author_nickname: entity.author.and_then(|a| a.nickname),
        }
    }
}

#[derive(Debug, Serialize)]
struct FishTtsRequest {
    text: String,
    #[serde(rename = "reference_id")]
    reference_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_rate: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct FishTts {
    api_key: String,
    reference_id: String,
    proxy_url: Option<String>,
    timeout_secs: u64,
    event_tx: Option<EventSender>,
    format: String,
    temperature: f32,
    sample_rate: u32,
}

impl FishTts {
    pub fn new(api_key: String) -> Self {
        Self {
            api_key,
            reference_id: String::new(),
            proxy_url: None,
            timeout_secs: DEFAULT_TTS_TIMEOUT_SECS,
            event_tx: None,
            format: "mp3".to_string(),
            temperature: 0.7,
            sample_rate: 44100,
        }
    }

    pub fn with_event_tx(mut self, event_tx: EventSender) -> Self {
        self.event_tx = Some(event_tx);
        self
    }

    /// Cloned attempt copy with the network timeout raised to `secs`
    /// (ROADMAP-147): the fallback mode raises the provider limit so its own
    /// attempt limit stays the binding constraint.
    pub fn with_synthesis_timeout_secs(mut self, secs: u64) -> Self {
        if self.timeout_secs < secs {
            self.timeout_secs = secs;
        }
        self
    }

    pub fn set_reference_id(&mut self, reference_id: String) {
        self.reference_id = reference_id;
    }

    pub fn set_proxy(&mut self, proxy_url: Option<String>) {
        self.proxy_url = proxy_url;
    }

    pub fn set_format(&mut self, format: String) {
        self.format = format;
    }

    pub fn set_temperature(&mut self, temperature: f32) {
        self.temperature = temperature;
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
    }

    pub fn reference_id(&self) -> &str {
        &self.reference_id
    }

    /// Загрузить изображение через прокси (возвращает base64 data URL)
    pub async fn fetch_image(image_url: &str, proxy_url: Option<&str>) -> Result<String, String> {
        debug!(safe_url = %secret_log::safe_url_for_log(image_url), "Fetching Fish Audio image");

        let timeout = Duration::from_secs(30);

        let client = proxy_utils::build_client_with_proxy(proxy_url, timeout)?;

        let response = client.get(image_url).send().await.map_err(|e| {
            match proxy_utils::classify_transport_error(&e) {
                proxy_utils::TransportErrorKind::Timeout => {
                    format!("Image request timed out after {}s", timeout.as_secs())
                }
                proxy_utils::TransportErrorKind::Connect => {
                    format!("Failed to connect to image server: {}", e)
                }
                proxy_utils::TransportErrorKind::Other => {
                    format!("Failed to fetch image: {}", e)
                }
            }
        })?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(format!(
                "Failed to fetch image ({}): {}",
                status.as_u16(),
                error_text
            ));
        }

        // Determine content type from URL or response
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_string();

        let image_bytes = response
            .bytes()
            .await
            .map_err(|e| format!("Failed to read image data: {}", e))?
            .to_vec();

        debug!(
            size = image_bytes.len(),
            content_type, "Image fetched successfully"
        );

        // Encode to base64
        let base64_data = base64::engine::general_purpose::STANDARD.encode(&image_bytes);
        Ok(format!("data:{};base64,{}", content_type, base64_data))
    }

    /// Получить список моделей из Fish Audio API
    pub async fn list_models(
        api_key: &str,
        proxy_url: Option<&str>,
        page_size: u32,
        page_number: u32,
        title: Option<&str>,
        language: Option<&str>,
    ) -> Result<(i32, Vec<VoiceModel>), String> {
        let timeout = Duration::from_secs(30);

        let client = proxy_utils::build_client_with_proxy(proxy_url, timeout)?;

        let mut request = client
            .get("https://api.fish.audio/model")
            .header("Authorization", format!("Bearer {}", api_key))
            .query(&[("page_size", page_size), ("page_number", page_number)]);

        if let Some(title) = title {
            request = request.query(&[("title", title)]);
        }

        if let Some(language) = language {
            request = request.query(&[("language", language)]);
        }

        let response = request
            .send()
            .await
            .map_err(|e| format!("Failed to fetch models: {}", e))?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(format!(
                "Failed to list models ({}): {}",
                status, error_text
            ));
        }

        let models_response: ListModelsResponse = response
            .json()
            .await
            .map_err(|e| format!("Failed to parse response: {}", e))?;

        let models: Vec<VoiceModel> = models_response
            .items
            .into_iter()
            .map(|m| m.into())
            .collect();

        Ok((models_response.total, models))
    }

    fn build_client(&self) -> Result<Client, String> {
        let timeout = Duration::from_secs(self.timeout_secs);
        proxy_utils::build_client_with_proxy(self.proxy_url.as_deref(), timeout)
    }
}

#[async_trait]
impl TtsEngine for FishTts {
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, String> {
        let client = self.build_client()?;

        if self.reference_id.is_empty() {
            return Err("Fish Audio reference_id (voice model) is not set. Please add a voice model in settings.".to_string());
        }

        let request = FishTtsRequest {
            text: text.to_string(),
            reference_id: self.reference_id.clone(),
            temperature: Some(self.temperature),
            format: Some(self.format.clone()),
            sample_rate: Some(self.sample_rate),
        };

        let response = client
            .post("https://api.fish.audio/v1/tts")
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json")
            .header("model", "s2-pro")
            .json(&request)
            .send()
            .await
            .map_err(|e| match proxy_utils::classify_transport_error(&e) {
                proxy_utils::TransportErrorKind::Timeout => {
                    format!("Fish Audio timeout ({}s)", self.timeout_secs)
                }
                proxy_utils::TransportErrorKind::Connect => {
                    format!("Fish Audio connection failed: {}", e)
                }
                proxy_utils::TransportErrorKind::Other => {
                    format!("Failed to send TTS request: {}", e)
                }
            })?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response.text().await.unwrap_or_default();
            return Err(format!(
                "TTS request failed ({}): {}",
                status.as_u16(),
                error_text
            ));
        }

        let audio_data = response
            .bytes()
            .await
            .map_err(|e| format!("Failed to read audio data: {}", e))?
            .to_vec();

        Ok(audio_data)
    }
}
